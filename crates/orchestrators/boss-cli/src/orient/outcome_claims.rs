use serde_json::Value;
use std::future::Future;
use std::time::Duration;

const POOL: &str = "host:w-1";
// The normal allocation has four slots. Allow a bounded observation even
// when the configuration changes, without adding an unbounded startup fanout.
const MAX_RUN_READS: usize = 8;
const HISTORY: &str = "24h split unavailable: outcome share is not recorded on claims";

struct HostRuns<'a> {
    at: chrono::DateTime<chrono::FixedOffset>,
    to_classify: Vec<&'a Value>,
    expired: usize,
    other: usize,
}

fn host_runs(map: &Value) -> Result<HostRuns<'_>, &'static str> {
    if map["truncated"] != false || !map["within"].is_null() {
        return Err("claims list is incomplete");
    }
    let as_of = map["as_of"].as_i64().ok_or("claims cut is missing")?;
    let projection = &map["projection"];
    if projection["through"].as_i64() != Some(as_of)
        || projection["observed_audit_head"].as_i64() != Some(as_of)
        || !projection
            .get("source_unavailable_at")
            .is_some_and(Value::is_null)
    {
        return Err("claims projection is stale or unavailable");
    }
    let at = map["as_of_at"]
        .as_str()
        .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
        .ok_or("claims cut timestamp is missing")?;
    let pools = map["pools"]
        .as_array()
        .ok_or("claims pool list is missing")?;
    if !pools
        .iter()
        .any(|row| row["pool_key"] == POOL && row["pool"]["kind"] == "flow")
    {
        return Err("the host pool has no flow declaration in this cut");
    }
    let claims = map["claims"].as_array().ok_or("claims list is missing")?;
    let mut host = HostRuns {
        at,
        to_classify: Vec::new(),
        expired: 0,
        other: 0,
    };
    let on_host = |allocation: &Value| allocation["pool"] == POOL;
    for claim in claims {
        let allocations = claim["allocations"]
            .as_array()
            .ok_or("claims list has a row without allocations")?;
        let acquisition = &claim["resource_acquisition"];
        let kind = acquisition["workflow_kind"].as_str();
        if kind == Some("agent-run") && claim["lease_expired"] == true {
            // Expiry releases the flow reservation. The original acquisition still names the host.
            let original_allocations = acquisition["allocations"]
                .as_array()
                .ok_or("expired run has no original allocations")?;
            if original_allocations.iter().any(on_host) {
                host.expired += 1;
            }
            continue;
        }
        if !allocations.iter().any(on_host) {
            continue;
        }
        if kind.is_some_and(|kind| kind != "agent-run") {
            host.other += 1;
            continue;
        }
        if host.to_classify.len() == MAX_RUN_READS {
            return Err("run count exceeds the observation bound");
        }
        host.to_classify.push(claim);
    }
    Ok(host)
}

enum Work {
    Outcome,
    Upkeep,
    Review,
    Emergency,
}

async fn classify<F, Fut>(row: &Value, get: &F) -> Option<Work>
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = anyhow::Result<Option<Value>>>,
{
    let run_id = uuid::Uuid::parse_str(row["job_id"].as_str()?).ok()?;
    let step_id = row["step_id"].as_str()?;
    let holder = row["holder"].as_str()?;
    let acquisition = &row["resource_acquisition"];
    let claim_id = acquisition["id"].as_str()?;
    if row["lease_expired"] != false
        || acquisition["workflow_kind"] != "agent-run"
        || acquisition["job_id"] != row["job_id"]
        || acquisition["step_id"] != step_id
        || acquisition["holder"] != holder
    {
        return None;
    }
    let run = get(format!("/api/jobs/{run_id}")).await.ok()??;
    if run["id"] != row["job_id"] || run["kind"] != "agent-run" || run["status"] != "open" {
        return None;
    }
    let matches_claim = run["steps"].as_array()?.iter().any(|step| {
        step["id"] == step_id
            && step["spec_slug"] == "building"
            && step["status"] == "active"
            && step["assignee_id"] == holder
            && step
                .pointer("/metadata/resource_claim/id")
                .and_then(Value::as_str)
                == Some(claim_id)
    });
    if !matches_claim {
        return None;
    }
    let delivery = &run["metadata"];
    match (delivery["profile"].as_str()?, delivery["step"].as_str()?) {
        ("reviewer" | "tenant-reviewer", "review" | "landed-review") => Some(Work::Review),
        ("builder" | "tenant-builder", "build") => {
            if !delivery["repair"].is_null() {
                uuid::Uuid::parse_str(delivery["repair"]["car"].as_str()?).ok()?;
                return Some(Work::Upkeep);
            }
            let packet_id = uuid::Uuid::parse_str(delivery["packet"].as_str()?).ok()?;
            let parent = get(format!("/api/jobs/{packet_id}")).await.ok()??;
            if parent["id"] != delivery["packet"] || parent["status"] != "open" {
                return None;
            }
            let tag = boss_jobs::effective_company_outcome(
                parent["kind"].as_str()?,
                parent["metadata"]
                    .as_object()?
                    .get(boss_jobs::COMPANY_OUTCOME_KEY),
            )?;
            // Through the one reader (car 2b-1 of design 67f17da0): a row
            // with no priority, or one that is not a stored word, judges
            // nothing, as its deserialize did. An emergency is the
            // emergency lane's, asked by name (review 1157e2b7, B1).
            if boss_core::priority::is_emergency(boss_core::priority::on_wire(&parent["priority"])?)
            {
                return Some(Work::Emergency);
            }
            // A paused outcome's tag is still registered but takes no
            // outcome share (backlog 4cefcaad): its build is upkeep.
            if crate::company_outcomes::takes_outcome_share(tag) {
                Some(Work::Outcome)
            } else if crate::company_outcomes::validate_slug(tag).is_ok() {
                Some(Work::Upkeep)
            } else {
                None
            }
        }
        _ => None,
    }
}

pub(super) async fn line<F, Fut>(map: &Value, get: F) -> String
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = anyhow::Result<Option<Value>>>,
{
    let unavailable =
        |why| format!("  W-1 OUTCOME SHARE — currently unavailable: {why} · {HISTORY}");
    let HostRuns {
        at,
        to_classify,
        expired,
        other,
    } = match host_runs(map) {
        Ok(basis) => basis,
        Err(why) => return unavailable(why),
    };
    let observation = tokio::time::timeout(Duration::from_secs(8), async {
        let (mut outcome, mut upkeep, mut reviews, mut emergency, mut unclassified) =
            (0, 0, 0, 0, 0);
        for claim in to_classify {
            match classify(claim, &get).await {
                Some(Work::Outcome) => outcome += 1,
                Some(Work::Upkeep) => upkeep += 1,
                Some(Work::Review) => reviews += 1,
                Some(Work::Emergency) => emergency += 1,
                None => unclassified += 1,
            }
        }
        (outcome, upkeep, reviews, emergency, unclassified)
    })
    .await;
    match observation {
        Ok((outcome, upkeep, reviews, emergency, unclassified)) => format!(
            "  W-1 OUTCOME SHARE — agent-run claims at {} with current packet priorities and tags · {outcome} outcome · {upkeep} upkeep · {reviews} reviews · {unclassified} unclassified · {other} other w-1 claims · {emergency} emergency builds (share unknown) · {expired} lease-expired (outside BINDING) · {HISTORY}",
            at.to_rfc3339()
        ),
        Err(_) => unavailable("run and packet reads timed out"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const RUN: &str = "88888888-1111-4111-8111-111111111111";
    const STEP: &str = "99999999-1111-4111-8111-111111111111";
    const PARENT: &str = "aaaaaaaa-1111-4111-8111-111111111111";
    const CLAIM: &str = "bbbbbbbb-1111-4111-8111-111111111111";

    fn reading() -> Value {
        json!({
            "as_of": 42,
            "as_of_at": "2026-11-30T20:13:27Z",
            "projection": {
                "through": 42, "observed_audit_head": 42,
                "source_unavailable_at": null
            },
            "truncated": false,
            "pools": [{"pool_key": "host:w-1", "pool": {"kind": "flow"}}],
            "claims": [{
                "job_id": RUN, "step_id": STEP, "holder": "agent-codex",
                "lease_expired": false, "allocations": [{"pool": "host:w-1"}],
                "resource_acquisition": {
                    "workflow_kind": "agent-run", "id": CLAIM,
                    "job_id": RUN, "step_id": STEP, "holder": "agent-codex"
                }
            }]
        })
    }

    fn run(step: &str, profile: &str, repair: Value) -> Value {
        json!({
            "id": RUN, "kind": "agent-run", "status": "open",
            "metadata": {"step": step, "profile": profile, "repair": repair, "packet": PARENT},
            "steps": [{
                "id": STEP, "spec_slug": "building", "status": "active",
                "assignee_id": "agent-codex", "metadata": {"resource_claim": {"id": CLAIM}}
            }]
        })
    }

    fn parent(tag: Value) -> Value {
        json!({
            "id": PARENT, "kind": "backlog-item", "status": "open", "priority": "standard",
            "metadata": {"company_outcome": tag}
        })
    }

    async fn observe(map: &Value, run: Option<Value>, parent: Option<Value>) -> String {
        line(map, |path| {
            let result = if path == format!("/api/jobs/{RUN}") {
                run.clone()
            } else if path == format!("/api/jobs/{PARENT}") {
                parent.clone()
            } else {
                panic!("unexpected read: {path}");
            };
            async { Ok(result) }
        })
        .await
    }

    #[tokio::test]
    async fn orient_reports_a_ranked_outcome_and_names_missing_history() {
        let line = observe(
            &reading(),
            Some(run("build", "builder", Value::Null)),
            Some(parent(json!("development-station"))),
        )
        .await;
        assert!(
            line.contains("1 outcome · 0 upkeep · 0 reviews · 0 unclassified"),
            "{line}"
        );
        assert!(line.contains("24h split unavailable"), "{line}");
    }

    /// A paused outcome keeps its tag but takes no outcome share (backlog
    /// 4cefcaad), so a build of its item is counted as upkeep.
    #[tokio::test]
    async fn a_build_tagged_with_a_paused_outcome_is_counted_as_upkeep() {
        let line = observe(
            &reading(),
            Some(run("build", "builder", Value::Null)),
            Some(parent(json!("public-front-door"))),
        )
        .await;
        assert!(
            line.contains("0 outcome · 1 upkeep · 0 reviews · 0 unclassified"),
            "{line}"
        );
    }

    #[tokio::test]
    async fn emergency_backlog_builds_are_counted_separately() {
        for tag in [json!("public-front-door"), Value::Null] {
            let mut source = parent(tag);
            source["priority"] = json!("emergency");
            let line = observe(
                &reading(),
                Some(run("build", "builder", Value::Null)),
                Some(source),
            )
            .await;
            assert!(line.contains("0 outcome · 0 upkeep"), "{line}");
            assert!(
                line.contains("1 emergency builds (share unknown)"),
                "{line}"
            );
        }
    }

    #[tokio::test]
    async fn an_unknown_source_priority_leaves_the_build_unclassified() {
        for priority in [Value::Null, json!("unknown")] {
            let mut source = parent(json!("public-front-door"));
            source["priority"] = priority;
            let line = observe(
                &reading(),
                Some(run("build", "builder", Value::Null)),
                Some(source),
            )
            .await;
            assert!(line.contains("0 outcome · 0 upkeep"), "{line}");
            assert!(line.contains("1 unclassified"), "{line}");
        }
    }

    #[tokio::test]
    async fn a_review_or_repair_uses_upkeep_capacity_even_with_a_ranked_parent() {
        let scenarios = [
            (
                run("review", "reviewer", Value::Null),
                "0 outcome · 0 upkeep · 1 reviews · 0 unclassified",
            ),
            (
                run("build", "builder", json!({"car": PARENT})),
                "0 outcome · 1 upkeep · 0 reviews · 0 unclassified",
            ),
        ];
        for (run, expected) in scenarios {
            let line = observe(&reading(), Some(run), Some(parent(json!("build-runner")))).await;
            assert!(line.contains(expected), "{line}");
        }
    }

    #[tokio::test]
    async fn an_old_untagged_build_is_upkeep_and_an_unregistered_tag_is_unknown() {
        let reads = [
            (
                Value::Null,
                "0 outcome · 1 upkeep · 0 reviews · 0 unclassified",
            ),
            (
                json!("unregistered"),
                "0 outcome · 0 upkeep · 0 reviews · 1 unclassified",
            ),
        ];
        for (tag, expected) in reads {
            let line = observe(
                &reading(),
                Some(run("build", "builder", Value::Null)),
                Some(parent(tag)),
            )
            .await;
            assert!(line.contains(expected), "{line}");
        }
    }

    #[tokio::test]
    async fn no_parent_read_and_a_mismatched_claim_never_become_upkeep() {
        let builder = run("build", "builder", Value::Null);
        let missing = observe(&reading(), Some(builder.clone()), None).await;
        assert!(missing.contains("1 unclassified"), "{missing}");

        let mut changed = builder;
        changed["steps"][0]["metadata"]["resource_claim"]["id"] = json!(RUN);
        let mismatch = observe(&reading(), Some(changed), Some(parent(Value::Null))).await;
        assert!(mismatch.contains("1 unclassified"), "{mismatch}");
    }

    #[tokio::test]
    async fn stale_or_truncated_claims_do_not_report_an_observed_zero() {
        let mut truncated = reading();
        truncated["truncated"] = json!(true);
        let mut stale = reading();
        stale["projection"]["observed_audit_head"] = json!(43);
        let mut source_lost = reading();
        source_lost["projection"]["source_unavailable_at"] = json!("2026-11-30T20:13:27Z");
        for map in [truncated, stale, source_lost] {
            let line = observe(&map, None, None).await;
            assert!(line.contains("currently unavailable"), "{line}");
            assert!(!line.contains("0 outcome"), "{line}");
            assert!(line.contains("24h split unavailable"), "{line}");
        }
    }

    #[tokio::test]
    async fn expired_w1_run_claims_and_other_w1_draws_stay_visible() {
        fn expired_claim(pool: &str) -> boss_jobs::claims_console::OpenClaim {
            serde_json::from_value(json!({
                "job_id": RUN, "step_id": STEP, "holder": "agent-codex",
                "since": "2026-11-30T16:13:27Z",
                "lease_unavailable": "", "lease_expired": true,
                "stock_obligations": [], "allocations": [],
                "resource_acquisition": {
                    "version": 3, "id": CLAIM, "generation": 1,
                    "workflow_kind": "agent-run", "workflow_version": 1,
                    "job_id": RUN, "step_id": STEP, "holder": "agent-codex",
                    "bill": {}, "observed": [],
                    "allocations": [{"pool": pool, "version": 1, "amount": "2.5"}]
                }
            }))
            .unwrap()
        }

        let mut claims = reading();
        let mut gate = claims["claims"][0].clone();
        gate["resource_acquisition"]["workflow_kind"] = json!("gate-run");
        claims["claims"] = json!([
            expired_claim("host:elsewhere"),
            expired_claim("host:w-1"),
            gate
        ]);
        let line = line(
            &claims,
            |path| async move { panic!("unexpected read: {path}") },
        )
        .await;
        assert!(line.contains("1 lease-expired"), "{line}");
        assert!(line.contains("1 lease-expired (outside BINDING)"), "{line}");
        assert!(
            line.contains("0 outcome · 0 upkeep · 0 reviews · 0 unclassified · 1 other w-1 claims"),
            "{line}"
        );
    }
}
