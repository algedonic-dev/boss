//! The cohort mode, pinned two ways: the pure parse and verdict read,
//! and the whole run through the REAL jobs router, its convert door and
//! an in-memory registry — so "moves only the clean ones", "a dry run
//! writes nothing" and "the cohort's verdict is the per-packet verdict"
//! are judged on the packets and the log, not on the report's words
//! (backlog 56b81861).

use serde_json::json;

use super::{Outcome, Verdict, parse_cohort, verdict_of};

#[test]
fn a_cohort_reads_its_kind_and_its_versions_bare_ranged_or_as_printed() {
    let c = parse_cohort("backlog-item@v16-v18,20").expect("parsed");
    assert_eq!(c.kind, "backlog-item");
    assert_eq!(c.ranges, vec![(16, 18), (20, 20)]);
    for v in [16, 17, 18, 20] {
        assert!(c.holds(v), "v{v} is in the cohort");
    }
    for v in [15, 19, 21] {
        assert!(!c.holds(v), "v{v} is not");
    }
    assert_eq!(c.versions_word(), "v16-v18,v20");
}

#[test]
fn an_unreadable_cohort_is_refused_before_any_request() {
    for bad in [
        "backlog-item",
        "@16",
        "backlog-item@",
        "backlog-item@latest",
        "backlog-item@18-16",
        "backlog item@16",
        "kind=x&status=closed@16",
    ] {
        assert!(parse_cohort(bad).is_err(), "{bad:?} must be refused");
    }
}

#[test]
fn the_verdict_is_read_off_the_preview_never_re_decided() {
    assert_eq!(
        verdict_of(&json!({"convertible": true, "from": 1, "to": 2, "obstacles": []})),
        Verdict::Clean
    );
    assert_eq!(
        verdict_of(&json!({
            "convertible": false, "from": 1, "to": 2,
            "obstacles": [
                {"step": "scope", "reason": "required field added"},
                {"step": null, "reason": "v2 is a draft"},
            ],
        })),
        Verdict::Refused(vec![
            ("scope".into(), "required field added".into()),
            ("(protocol)".into(), "v2 is a draft".into()),
        ])
    );
    assert_eq!(
        verdict_of(&json!({
            "converted": false, "convertible": false,
            "reason": "already pinned to that version", "workflow_version": 2,
        })),
        Verdict::Already("already pinned to that version".into())
    );
    // Not convertible and silent about why is still a refusal.
    assert!(matches!(
        verdict_of(&json!({"convertible": false})),
        Verdict::Refused(_)
    ));
}

mod through_the_router {
    use std::sync::Arc;

    use boss_jobs::registry::{WorkflowSpec, seedable_platform_workflows};
    use boss_jobs::{InMemoryJobs, InMemoryWorkflows, WorkflowRegistry};
    use boss_policy_client::{FakePolicyClient, PolicyClient, Scope, controls};
    use serde_json::{Value, json};

    use super::super::{Cohort, Outcome, Verdict, parse_cohort, render, run_on};
    use crate::steps::Wire;

    const KIND: &str = "ship-a-change";
    const ADMIN: &str = "emp-bootstrap-admin";

    struct Fixture {
        wire: Wire,
        jobs: Arc<InMemoryJobs>,
        kinds: Arc<InMemoryWorkflows>,
    }

    /// The jobs router with the platform workflows seeded, and a policy
    /// in which the platform-admin the wire signs as writes jobs and
    /// publishes protocols — the authority the convert door asks.
    async fn fixture() -> Fixture {
        let kinds = Arc::new(InMemoryWorkflows::for_fixture());
        for spec in seedable_platform_workflows() {
            kinds.seed(spec).expect("seed platform kind");
        }
        let jobs = Arc::new(InMemoryJobs::new());
        // Granted through the declared controls the doors ask, never a
        // raw pair (every_door_is_a_declared_control).
        let mut policy = FakePolicyClient::builder();
        for control in [
            &controls::CREATE_JOB,
            &controls::READ_JOB,
            &controls::UPDATE_JOB,
            &controls::UPDATE_STEP,
            &controls::PUBLISH_WORKFLOW,
        ] {
            policy = policy.allow(
                "platform-admin",
                control.action(),
                control.resource(),
                Scope::All,
            );
        }
        let policy: Arc<dyn PolicyClient> = Arc::new(policy.build());
        let bus = boss_testing::RecordingEventBus::new();
        let bus_dyn: Arc<dyn boss_core::port::EventBus> = bus.clone();
        let publisher = boss_core::publisher::DomainPublisher::new(bus_dyn, "jobs");
        let state = boss_jobs::http::JobsApiState {
            kind_registry: Some(kinds.clone() as Arc<dyn WorkflowRegistry>),
            ..boss_jobs::http::JobsApiState::minimal(
                jobs.clone(),
                bus,
                publisher,
                policy,
                Arc::new(boss_clock_client::WallClockClient),
            )
        };
        let app = boss_jobs::http::router(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let wire = Wire::at(
            format!("http://{addr}"),
            Some(crate::identity::Caller {
                id: ADMIN.into(),
                source: crate::identity::Source::Env,
            }),
        )
        .unwrap();
        Fixture { wire, jobs, kinds }
    }

    impl Fixture {
        /// A packet opened under the active version — with `scope`
        /// completed when `scoped`, so a target that adds a required
        /// field to `scope` would demand that evidence retroactively.
        async fn open(&self, scoped: bool) -> String {
            let job = self
                .wire
                .call(
                    reqwest::Method::POST,
                    "/api/jobs",
                    Some(json!({
                        "kind": KIND,
                        "subject": {"subject_kind": "custom", "id": "feat/x"},
                        "title": if scoped { "scoped" } else { "unscoped" },
                        "owner_id": ADMIN,
                        "status": "open", "priority": "standard",
                        "metadata": {}, "tags": [],
                    })),
                )
                .await
                .expect("job create")
                .expect("a created job");
            let id = job["id"].as_str().expect("job id").to_string();
            if scoped {
                self.complete(&id, "scope", json!({"summary": "s", "excludes": "e"}))
                    .await;
            }
            id
        }

        async fn complete(&self, id: &str, slug: &str, fields: Value) {
            let packet = self.wire.packet(id).await.expect("packet");
            let step_id = packet["steps"]
                .as_array()
                .expect("steps")
                .iter()
                .find(|s| s["spec_slug"] == slug)
                .and_then(|s| s["id"].as_str())
                .expect("the step")
                .to_string();
            self.wire
                .call(
                    reqwest::Method::PATCH,
                    &format!("/api/jobs/{id}/steps/{step_id}/metadata"),
                    Some(fields),
                )
                .await
                .expect("write the step's keys");
            self.wire
                .call(
                    reqwest::Method::PUT,
                    &format!("/api/jobs/{id}/steps/{step_id}"),
                    Some(json!({"status": "completed"})),
                )
                .await
                .expect("complete the step");
        }

        async fn pinned(&self, id: &str) -> i64 {
            self.wire.packet(id).await.expect("packet")["workflow_version"]
                .as_i64()
                .expect("pinned")
        }

        async fn repins(&self, id: &str) -> usize {
            self.wire
                .packet(id)
                .await
                .expect("packet")
                .pointer("/metadata/repins")
                .and_then(Value::as_array)
                .map_or(0, Vec::len)
        }

        fn repinned_events(&self) -> Vec<Value> {
            self.jobs
                .recorded_events()
                .into_iter()
                .filter(|e| e.kind == boss_jobs::events::JOB_REPINNED)
                .map(|e| e.payload)
                .collect()
        }

        /// Publish the next version, which requires a new field on
        /// `scope`: a packet that completed `scope` is refused (the
        /// evidence would be demanded retroactively), one that has not
        /// is clean. Retire-then-seed, the shape a publish leaves.
        async fn publish_scope_requirement(&self) -> i64 {
            let mut spec: WorkflowSpec = seedable_platform_workflows()
                .into_iter()
                .find(|s| s.kind == KIND)
                .expect("ship-a-change is a platform workflow");
            spec.version += 1;
            spec.steps
                .iter_mut()
                .find(|s| s.title == "scope")
                .expect("scope")
                .fields
                .push(boss_core::job::StepField {
                    required: true,
                    ..boss_core::job::StepField::new("blast_radius", "string")
                });
            let version = spec.version;
            self.kinds
                .retire(
                    KIND,
                    &boss_core::actor::ActorId::Human(ADMIN.into()),
                    chrono::Utc::now(),
                )
                .await
                .expect("retire the admission version");
            self.kinds.seed(spec).expect("seed the target");
            i64::from(version)
        }
    }

    /// Three cohort members — one scoped (refused), two not (clean) —
    /// plus a packet admitted under the target, which is outside the
    /// cohort. Answers (refused, [clean, clean], outside, from, to).
    async fn a_mixed_cohort(f: &Fixture) -> (String, [String; 2], String, Cohort, i64) {
        let refused = f.open(true).await;
        let clean = [f.open(false).await, f.open(false).await];
        let from = f.pinned(&refused).await;
        let to = f.publish_scope_requirement().await;
        let outside = f.open(false).await;
        assert_eq!(f.pinned(&outside).await, to, "admitted under the target");
        let cohort = parse_cohort(&format!("{KIND}@v{from}")).expect("cohort");
        (refused, clean, outside, cohort, to)
    }

    fn member<'r>(r: &'r super::super::Report, id: &str) -> &'r super::super::Member {
        r.members
            .iter()
            .find(|m| m.id == id)
            .unwrap_or_else(|| panic!("{id} is a member: {r:?}"))
    }

    /// THE DELIVERABLE: the clean members move, each through the
    /// per-packet door, each on the record (its `repins` entry and one
    /// `jobs.job.repinned` event); the refused one stays where it was
    /// and is listed with its reason; the packet outside the cohort is
    /// untouched. Read with a page of two, so the four open rows take
    /// two pages and the read is still whole.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cohort_moves_only_its_clean_packets_and_records_each_repin() {
        let f = fixture().await;
        let (refused, clean, outside, cohort, to) = a_mixed_cohort(&f).await;
        let from = f.pinned(&refused).await;

        let report = run_on(&f.wire, &cohort, None, false, 2, None)
            .await
            .expect("the run");

        assert_eq!((report.read, report.total), (4, 4), "every open row read");
        assert_eq!(report.members.len(), 3, "{report:?}");
        assert_eq!(
            (report.clean(), report.refused(), report.moved()),
            (2, 1, 2)
        );
        for id in &clean {
            assert_eq!(f.pinned(id).await, to, "{id} moved");
            assert_eq!(f.repins(id).await, 1, "{id} moved on the record");
            assert_eq!(member(&report, id).outcome, Outcome::Moved(to));
        }
        assert_eq!(f.pinned(&refused).await, from, "the refused packet stays");
        assert_eq!(f.repins(&refused).await, 0);
        assert!(matches!(
            &member(&report, &refused).verdict,
            Verdict::Refused(o) if o.iter().any(|(step, _)| step == "scope")
        ));
        assert_eq!(f.repins(&outside).await, 0, "outside the cohort");

        let events = f.repinned_events();
        assert_eq!(events.len(), 2, "one event per move: {events:?}");
        let mut moved: Vec<&str> = events.iter().filter_map(|e| e["job_id"].as_str()).collect();
        moved.sort_unstable();
        let mut want: Vec<&str> = clean.iter().map(String::as_str).collect();
        want.sort_unstable();
        assert_eq!(moved, want);

        let out = render(&report);
        assert!(out.contains("  clean     2"), "{out}");
        assert!(out.contains("  refused   1"), "{out}");
        assert!(out.contains("  moved     2"), "{out}");
        assert!(out.contains(&refused), "the refused packet is named: {out}");
        assert!(out.contains("      scope: "), "with its reason: {out}");
        report
            .verdict()
            .expect("a run that moved what it could passes");
    }

    /// `--dry-run` writes nothing: no packet moves, no `repins`, no
    /// event — and it answers the same counts the move would act on.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_dry_run_writes_nothing() {
        let f = fixture().await;
        let (refused, clean, _outside, cohort, _to) = a_mixed_cohort(&f).await;
        let from = f.pinned(&refused).await;

        let report = run_on(&f.wire, &cohort, None, true, 2, None)
            .await
            .expect("the dry run");

        assert_eq!(
            (report.clean(), report.refused(), report.moved()),
            (2, 1, 0)
        );
        for id in clean.iter().chain([&refused]) {
            assert_eq!(f.pinned(id).await, from, "{id} stays");
            assert_eq!(f.repins(id).await, 0, "{id} has no repins");
            assert_eq!(member(&report, id).outcome, Outcome::Stayed);
        }
        assert!(f.repinned_events().is_empty(), "no event");
        assert!(render(&report).contains("dry run — nothing written"));
    }

    /// ONE FUNCTION, NOT A SECOND IMPLEMENTATION: each member's verdict
    /// is exactly what the per-packet verdict answers for that packet
    /// alone, body for body.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_cohort_verdict_is_the_per_packet_verdict() {
        let f = fixture().await;
        let (_refused, _clean, _outside, cohort, _to) = a_mixed_cohort(&f).await;

        let report = run_on(&f.wire, &cohort, None, true, 100, None)
            .await
            .expect("the dry run");

        assert_eq!(report.members.len(), 3);
        for m in &report.members {
            let alone = crate::job::judge(&f.wire, &m.id, None)
                .await
                .expect("the per-packet verdict");
            assert_eq!(m.preview.as_ref(), Some(&alone), "{}", m.id);
            assert_eq!(m.verdict, super::super::verdict_of(&alone), "{}", m.id);
        }
    }

    /// BOUNDED AND RESUMABLE: `--limit 1` moves one clean packet and
    /// leaves the other; the same command run again finds the moved one
    /// gone from the cohort and moves the rest.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_limited_run_leaves_the_rest_and_the_same_command_resumes() {
        let f = fixture().await;
        let (refused, clean, _outside, cohort, to) = a_mixed_cohort(&f).await;

        let first = run_on(&f.wire, &cohort, None, false, 100, Some(1))
            .await
            .expect("the first run");
        assert_eq!((first.moved(), first.left()), (1, 1), "{first:?}");
        assert!(render(&first).contains("--limit 1"));

        let second = run_on(&f.wire, &cohort, None, false, 100, None)
            .await
            .expect("the second run");
        assert_eq!(second.members.len(), 2, "the moved packet left the cohort");
        assert_eq!((second.moved(), second.refused()), (1, 1));
        for id in &clean {
            assert_eq!(f.pinned(id).await, to, "{id} moved across the two runs");
        }
        assert_eq!(f.repins(&refused).await, 0);
        assert_eq!(f.repinned_events().len(), 2, "two moves, two events");
    }
}

/// A move that fails stops the run, and the exit says so: silence is
/// refused exactly like failure.
#[test]
fn a_failed_move_or_an_unjudged_member_is_not_a_pass() {
    let member = |verdict, outcome| super::Member {
        id: "m".into(),
        title: "t".into(),
        from: 1,
        preview: None,
        verdict,
        outcome,
    };
    let report = |members| super::Report {
        cohort: parse_cohort("k@1").unwrap(),
        to: None,
        dry_run: false,
        limit: None,
        read: 1,
        total: 1,
        members,
    };
    assert!(
        report(vec![member(Verdict::Clean, Outcome::Moved(2))])
            .verdict()
            .is_ok()
    );
    assert!(
        report(vec![member(Verdict::Clean, Outcome::Failed("409".into()))])
            .verdict()
            .is_err()
    );
    assert!(
        report(vec![member(
            Verdict::Unjudged("503".into()),
            Outcome::Stayed
        )])
        .verdict()
        .is_err()
    );
}

/// The cohort read is complete in DISTINCT packets or refused (review
/// ff17eca5 on car d59e29b5, 2026-11-13). The live list is newest-first
/// and OFFSET-paged, so a packet opened between two page reads shifts
/// every later page by one: the next page repeats a row and the last
/// row is never served. Counting consumed offset slots against `.total`
/// read that as complete and judged a partial cohort. Served here by a
/// scripted list that answers each offset with a fixed page and total.
mod paged_reads {
    use std::collections::HashMap;
    use std::sync::Arc;

    use axum::extract::{Query, State};
    use serde_json::{Value, json};

    use super::super::open_rows;
    use crate::steps::Wire;

    const KIND: &str = "backlog-item";

    fn row(id: &str) -> Value {
        json!({"id": id, "kind": KIND, "status": "open", "workflow_version": 16})
    }

    /// A list that answers `offset` with `(total, rows)`, and an empty
    /// page at any offset it was not given.
    async fn serving(pages: Vec<(usize, usize, Vec<Value>)>) -> Wire {
        let pages: Arc<HashMap<usize, (usize, Vec<Value>)>> = Arc::new(
            pages
                .into_iter()
                .map(|(offset, total, rows)| (offset, (total, rows)))
                .collect(),
        );
        let last_total = pages.values().map(|(t, _)| *t).max().unwrap_or(0);
        let app = axum::Router::new()
            .route(
                "/api/jobs",
                axum::routing::get(
                    move |State(pages): State<Arc<HashMap<usize, (usize, Vec<Value>)>>>,
                          Query(q): Query<HashMap<String, String>>| async move {
                        let offset: usize =
                            q.get("offset").and_then(|o| o.parse().ok()).unwrap_or(0);
                        let (total, rows) = pages
                            .get(&offset)
                            .cloned()
                            .unwrap_or((last_total, Vec::new()));
                        axum::Json(json!({"data": rows, "total": total}))
                    },
                ),
            )
            .with_state(pages);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Wire::at(format!("http://{addr}"), None).unwrap()
    }

    fn ids(rows: &[Value]) -> Vec<&str> {
        rows.iter()
            .filter_map(|r| r.get("id").and_then(Value::as_str))
            .collect()
    }

    /// The control: four distinct packets in two pages of two is the
    /// whole cohort, and is accepted.
    #[tokio::test]
    async fn complete_unique_pages_are_accepted() {
        let wire = serving(vec![
            (0, 4, vec![row("a"), row("b")]),
            (2, 4, vec![row("c"), row("d")]),
        ])
        .await;
        let (rows, total) = open_rows(&wire, KIND, 2).await.unwrap();
        assert_eq!(ids(&rows), ["a", "b", "c", "d"]);
        assert_eq!(total, 4);
    }

    /// The review's reproduction: `b` is served twice, `d` never. Four
    /// offset slots were consumed and three packets read — refused,
    /// naming the shortfall, before anything is judged.
    #[tokio::test]
    async fn a_duplicate_page_cannot_hide_an_unread_member() {
        let wire = serving(vec![
            (0, 4, vec![row("a"), row("b")]),
            (2, 4, vec![row("b"), row("c")]),
        ])
        .await;
        let err = open_rows(&wire, KIND, 2).await.unwrap_err();
        let said = format!("{err:#}");
        assert!(said.contains("3 distinct"), "names what was read: {said}");
        assert!(said.contains("4"), "names the total: {said}");
    }

    /// A row the read cannot name cannot be counted as covered, and is
    /// not silently dropped either.
    #[tokio::test]
    async fn a_row_without_an_identity_is_refused() {
        let wire = serving(vec![(0, 2, vec![row("a"), json!({"kind": KIND})])]).await;
        let err = open_rows(&wire, KIND, 2).await.unwrap_err();
        assert!(
            format!("{err:#}").contains("no id"),
            "names the unreadable row: {err:#}"
        );
    }

    /// The list changed under the read: the first page counted four, the
    /// second three. Three distinct rows reach the LAST total, but which
    /// three is a property of no single moment of the list — refused.
    #[tokio::test]
    async fn a_total_that_changes_mid_read_is_refused() {
        let wire = serving(vec![
            (0, 4, vec![row("a"), row("b")]),
            (2, 3, vec![row("c")]),
        ])
        .await;
        let err = open_rows(&wire, KIND, 2).await.unwrap_err();
        assert!(
            format!("{err:#}").contains("changed"),
            "names the moving total: {err:#}"
        );
    }
}
