use boss_jobs::cadence::{CadenceRepository, InMemoryCadence, NewFiring};
use chrono::{DateTime, Utc};
use serde_json::json;

struct BrokenPage {
    rows: Vec<NewFiring>,
    fail: bool,
}
#[async_trait::async_trait]
impl CadenceRepository for BrokenPage {
    async fn active_rules(
        &self,
    ) -> Result<Vec<boss_jobs::cadence::CadenceRuleRow>, boss_jobs::cadence::CadenceError> {
        Ok(vec![])
    }
    async fn last_firing(
        &self,
        _: &str,
    ) -> Result<Option<boss_jobs::cadence::LastFiring>, boss_jobs::cadence::CadenceError> {
        Ok(None)
    }
    async fn claim_firing(&self, _: &NewFiring) -> Result<bool, boss_jobs::cadence::CadenceError> {
        unreachable!()
    }
    async fn record_outcome(
        &self,
        _: &str,
        _: &boss_jobs::cadence::FiringOutcome,
    ) -> Result<(), boss_jobs::cadence::CadenceError> {
        unreachable!()
    }
    async fn firing_history(
        &self,
        _: &str,
        _: Option<&str>,
        _: Option<(DateTime<Utc>, String)>,
        _: usize,
    ) -> Result<Vec<NewFiring>, boss_jobs::cadence::CadenceError> {
        if self.fail {
            Err(boss_jobs::cadence::CadenceError::Storage(
                "fixture failed read".into(),
            ))
        } else {
            Ok(self.rows.clone())
        }
    }
}

fn at(s: &str) -> DateTime<Utc> {
    s.parse().unwrap()
}

#[tokio::test]
async fn older_success_is_separate_from_newest_unknown_and_conserves_the_whole_record() {
    let rule = serde_json::from_value(
        json!({"name":"history-rule","verb":"reconcile","basis":"wall","every_minutes":5}),
    )
    .unwrap();
    let repo = InMemoryCadence::new(vec![rule]);
    let rules = repo.active_rules().await.unwrap();
    let mut original = NewFiring {
        firing_id: "original-success".into(),
        rule_name: "history-rule".into(),
        verb: "reconcile".into(),
        basis: "wall".into(),
        fired_at: at("2026-10-16T00:00:00Z"),
        detail: json!({"rc":0,"extra_original":{"conserved":[1,2,3]},"observations":{"gate_queue":{
            "contract_version":1,"state":"completed","source_build":"exact-build",
            "observed_at":"2026-10-16T00:00:01Z","report":{"retained":[]},"error":null}}}),
    };
    repo.claim_firing(&original).await.unwrap();
    for (index, change) in [
        json!({"state":"unknown"}),
        json!({"state":"completed","error":"failed pass"}),
        json!({"state":"completed"}),
        json!(null),
    ]
    .into_iter()
    .enumerate()
    {
        let mut newer = original.clone();
        newer.firing_id = format!("newer-{index}");
        newer.fired_at = at("2026-10-16T00:01:00Z") + chrono::Duration::seconds(index as i64);
        newer.detail["observations"]["gate_queue"] = change;
        repo.claim_firing(&newer).await.unwrap();
    }
    let mut unrelated = original.clone();
    unrelated.firing_id = "latest-unrelated".into();
    unrelated.fired_at = at("2026-10-16T00:02:00Z");
    unrelated.detail = json!({"rc":1,"observations":{"another":{"state":"completed"}}});
    repo.claim_firing(&unrelated).await.unwrap();
    let now = at("2026-10-16T00:02:01Z");
    let reading = boss_jobs::gate_queue_observation::history(&repo, &rules, now, 2, 10).await;
    assert_eq!(reading["state"], "observed");
    assert_eq!(reading["record"], serde_json::to_value(&original).unwrap());
    // Qualification cannot stop before checking a returned page's entire
    // binding/order. Even a duplicate after a valid success invalidates it.
    let bad_page = BrokenPage {
        rows: vec![original.clone(), original.clone()],
        fail: false,
    };
    let corrupt = boss_jobs::gate_queue_observation::history(&bad_page, &rules, now, 2, 10).await;
    assert_eq!(corrupt["state"], "unknown");
    assert!(corrupt["record"].is_null());
    assert_eq!(
        corrupt["reads"][0]["rows"],
        serde_json::to_value(&bad_page.rows).unwrap()
    );
    let failed = BrokenPage {
        rows: vec![],
        fail: true,
    };
    assert_eq!(
        boss_jobs::gate_queue_observation::history(&failed, &rules, now, 2, 10).await["state"],
        "unknown"
    );
    let latest = repo.last_firing("history-rule").await.unwrap().unwrap();
    assert_eq!(
        boss_jobs::gate_queue_observation::project(
            &rules,
            &[("history-rule".into(), latest)],
            true,
            Some(now)
        )["state"],
        "unknown"
    );
    let bounded = boss_jobs::gate_queue_observation::history(&repo, &rules, now, 2, 1).await;
    assert_eq!(bounded["state"], "unknown");
    assert!(bounded["record"].is_null());
    assert!(
        bounded["reads"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty())
    );
    // A failed outcome cannot qualify merely because the nested pass says completed.
    original.firing_id = "newest-failed".into();
    original.fired_at = at("2026-10-16T00:02:00Z");
    original.detail["rc"] = json!(1);
    original.detail["observations"]["gate_queue"]["observed_at"] = json!("2026-10-16T00:02:00Z");
    repo.claim_firing(&original).await.unwrap();
    assert_eq!(
        boss_jobs::gate_queue_observation::history(&repo, &rules, now, 2, 10).await["record"]["firing_id"],
        "original-success"
    );
    let mut failed_pass = original.clone();
    failed_pass.firing_id = "completed-with-error".into();
    failed_pass.detail["rc"] = json!(0);
    failed_pass.detail["observations"]["gate_queue"]["error"] = json!("whole pass failed");
    repo.claim_firing(&failed_pass).await.unwrap();
    assert_eq!(
        boss_jobs::gate_queue_observation::history(&repo, &rules, now, 2, 10).await["record"]["firing_id"],
        "original-success"
    );
    // The actual yard HTTP reader must carry history alongside unknown
    // current health; a standalone helper is not the product contract.
    use std::sync::Arc;
    use tower::ServiceExt;
    let bus = boss_testing::RecordingEventBus::new();
    let mut state = boss_jobs::http::JobsApiState::minimal(
        Arc::new(boss_jobs::InMemoryJobs::new()),
        bus.clone(),
        boss_core::publisher::DomainPublisher::new(bus, "jobs"),
        Arc::new(boss_policy_client::PermissivePolicyClient),
        Arc::new(boss_clock_client::FixedClockClient::new(
            boss_clock_client::ClockNow {
                now,
                simulated: false,
                epoch_start: None,
                epoch_end: None,
                paused: false,
                restart_in_progress: false,
                warp_factor: None,
            },
        )),
    );
    state.cadence = Some(Arc::new(repo));
    let response = boss_jobs::http::router(state)
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/yard/status")
                .header(
                    "x-boss-user",
                    json!({"id":"agent-test","role":"platform-admin","access_tier":"operator"})
                        .to_string(),
                )
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(response.status().is_success(), "{}", response.status());
    let bytes = axum::body::to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    let wire: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(wire["gate_queue_supervision"]["state"], "unknown");
    assert_eq!(
        wire["gate_queue_supervision"]["last_successful"]["record"]["firing_id"],
        "original-success"
    );
}

/// Rules that answer after a set wait, counting how many reads are out at
/// once. A rule's page is its one record; `broken` fails instead, and
/// `endless` always has another full page that settles nothing.
struct Slow {
    rules: Vec<(&'static str, u64)>,
    broken: &'static str,
    endless: &'static str,
    out: std::sync::atomic::AtomicUsize,
    peak: std::sync::atomic::AtomicUsize,
    newest_peak: std::sync::atomic::AtomicUsize,
}

impl Slow {
    fn new(rules: &[(&'static str, u64)]) -> Self {
        Self {
            rules: rules.to_vec(),
            broken: "",
            endless: "",
            out: Default::default(),
            peak: Default::default(),
            newest_peak: Default::default(),
        }
    }
    fn rows(&self) -> Vec<boss_jobs::cadence::CadenceRuleRow> {
        self.rules
            .iter()
            .map(|(name, _)| {
                serde_json::from_value(
                    json!({"name":name,"verb":"reconcile","basis":"wall","every_minutes":5}),
                )
                .unwrap()
            })
            .collect()
    }
    async fn wait(&self, index: usize, peak: &std::sync::atomic::AtomicUsize) {
        use std::sync::atomic::Ordering::SeqCst;
        peak.fetch_max(self.out.fetch_add(1, SeqCst) + 1, SeqCst);
        tokio::time::sleep(std::time::Duration::from_millis(self.rules[index].1)).await;
        self.out.fetch_sub(1, SeqCst);
    }
    fn index(&self, rule: &str) -> Option<usize> {
        self.rules.iter().position(|(name, _)| *name == rule)
    }
    /// Rule `index` fired in second `index`, so the last rule is newest.
    fn firing(&self, index: usize) -> NewFiring {
        let fired = at("2026-10-16T00:00:00Z") + chrono::Duration::seconds(index as i64);
        NewFiring {
            firing_id: format!("firing-{index}"),
            rule_name: self.rules[index].0.into(),
            verb: "reconcile".into(),
            basis: "wall".into(),
            fired_at: fired,
            detail: json!({"rc":0,"observations":{"gate_queue":{
                "contract_version":1,"state":"completed","source_build":"b","error":null,
                "observed_at":fired.to_rfc3339(),"report":{"retained":[]}}}}),
        }
    }
}

#[async_trait::async_trait]
impl CadenceRepository for Slow {
    async fn active_rules(
        &self,
    ) -> Result<Vec<boss_jobs::cadence::CadenceRuleRow>, boss_jobs::cadence::CadenceError> {
        Ok(self.rows())
    }
    async fn last_firing(
        &self,
        rule: &str,
    ) -> Result<Option<boss_jobs::cadence::LastFiring>, boss_jobs::cadence::CadenceError> {
        // The yard also asks for its heartbeat rule, which is not here.
        let Some(index) = self.index(rule) else {
            return Ok(None);
        };
        self.wait(index, &self.newest_peak).await;
        let firing = self.firing(index);
        Ok(Some(boss_jobs::cadence::LastFiring {
            firing_id: firing.firing_id,
            fired_at: firing.fired_at,
            rc: Some(0),
            board_decision: None,
            observations: firing.detail["observations"].as_object().cloned(),
        }))
    }
    async fn claim_firing(&self, _: &NewFiring) -> Result<bool, boss_jobs::cadence::CadenceError> {
        unreachable!()
    }
    async fn record_outcome(
        &self,
        _: &str,
        _: &boss_jobs::cadence::FiringOutcome,
    ) -> Result<(), boss_jobs::cadence::CadenceError> {
        unreachable!()
    }
    async fn firing_history(
        &self,
        rule: &str,
        _: Option<&str>,
        before: Option<(DateTime<Utc>, String)>,
        _: usize,
    ) -> Result<Vec<NewFiring>, boss_jobs::cadence::CadenceError> {
        let index = self.index(rule).unwrap();
        self.wait(index, &self.peak).await;
        let mut firing = self.firing(index);
        if rule == self.broken {
            return Err(boss_jobs::cadence::CadenceError::Storage("broken".into()));
        }
        if rule == self.endless {
            firing.detail["rc"] = json!(1);
            firing.fired_at =
                before.map_or(firing.fired_at, |b| b.0) - chrono::Duration::seconds(1);
        }
        Ok(vec![firing])
    }
}

fn rules_read(reading: &serde_json::Value) -> Vec<&str> {
    reading["reads"]
        .as_array()
        .unwrap()
        .iter()
        .map(|read| read["rule"].as_str().unwrap())
        .collect()
}

/// The rules are read together, no more than four at once so one yard
/// read cannot take the pool (backlog aad6c5db), and the answer is the
/// one a read in turn gives, whichever rule answers first.
#[tokio::test(start_paused = true)]
async fn the_rules_are_read_together_and_answer_in_their_own_order() {
    use std::sync::atomic::Ordering::SeqCst;
    let names = [
        ("r0", 600),
        ("r1", 500),
        ("r2", 400),
        ("r3", 300),
        ("r4", 200),
        ("r5", 100),
    ];
    let repo = Slow::new(&names);
    let now = at("2026-10-16T00:01:00Z");
    let started = tokio::time::Instant::now();
    let reading = boss_jobs::gate_queue_observation::history(&repo, &repo.rows(), now, 1, 3).await;
    let took = started.elapsed().as_millis();
    assert_eq!(reading["state"], "observed");
    assert_eq!(reading["record"]["rule_name"], "r5");
    assert_eq!(rules_read(&reading), ["r0", "r1", "r2", "r3", "r4", "r5"]);
    let peak = repo.peak.load(SeqCst);
    assert!((2..=4).contains(&peak), "{peak} reads were out at once");
    assert!(took < 2100, "read in turn, these take 2100 ms: {took}");
}

/// The first rule in order that cannot be read is the one named, and the
/// pages listed stop with it, though a later rule may have failed sooner.
#[tokio::test(start_paused = true)]
async fn the_first_rule_in_order_that_fails_is_the_one_reported() {
    let now = at("2026-10-16T00:01:00Z");
    let mut repo = Slow::new(&[("r0", 400), ("r1", 300), ("r2", 1), ("r3", 1)]);
    repo.broken = "r1";
    repo.endless = "r2";
    let reading = boss_jobs::gate_queue_observation::history(&repo, &repo.rows(), now, 1, 3).await;
    assert_eq!(reading["state"], "unknown");
    assert_eq!(
        reading["reason"],
        "history read for r1 failed: storage: broken"
    );
    assert_eq!(rules_read(&reading), ["r0"]);
    assert!(reading["record"].is_null());

    repo.broken = "r3";
    let reading = boss_jobs::gate_queue_observation::history(&repo, &repo.rows(), now, 1, 3).await;
    assert_eq!(
        reading["reason"],
        "history read budget exhausted for r2; no complete last-success claim"
    );
    assert_eq!(rules_read(&reading), ["r0", "r1", "r2", "r2", "r2"]);
}

/// The rules' newest firings, which the current reading is judged from,
/// are read together too.
#[tokio::test(start_paused = true)]
async fn the_yard_reads_the_newest_firings_together() {
    use std::sync::Arc;
    use tower::ServiceExt;
    let repo = Arc::new(Slow::new(&[
        ("r0", 300),
        ("r1", 200),
        ("r2", 100),
        ("r3", 50),
        ("r4", 20),
    ]));
    let bus = boss_testing::RecordingEventBus::new();
    let now = at("2026-10-16T00:00:05Z");
    let mut state = boss_jobs::http::JobsApiState::minimal(
        Arc::new(boss_jobs::InMemoryJobs::new()),
        bus.clone(),
        boss_core::publisher::DomainPublisher::new(bus, "jobs"),
        Arc::new(boss_policy_client::PermissivePolicyClient),
        Arc::new(boss_clock_client::FixedClockClient::new(
            boss_clock_client::ClockNow {
                now,
                simulated: false,
                epoch_start: None,
                epoch_end: None,
                paused: false,
                restart_in_progress: false,
                warp_factor: None,
            },
        )),
    );
    state.cadence = Some(repo.clone());
    let response = boss_jobs::http::router(state)
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/yard/status")
                .header(
                    "x-boss-user",
                    json!({"id":"agent-test","role":"platform-admin","access_tier":"operator"})
                        .to_string(),
                )
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    let wire: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let supervision = &wire["gate_queue_supervision"];
    assert_eq!(supervision["state"], "completed", "{supervision}");
    assert_eq!(supervision["firing_id"], "firing-4");
    assert_eq!(
        supervision["last_successful"]["record"]["firing_id"],
        "firing-4"
    );
    let peak = repo.newest_peak.load(std::sync::atomic::Ordering::SeqCst);
    assert!((2..=4).contains(&peak), "{peak} reads were out at once");
}
