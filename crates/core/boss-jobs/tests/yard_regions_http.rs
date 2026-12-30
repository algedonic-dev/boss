//! `GET /api/yard/regions` — the IT system map's KPI read, end-to-end
//! through the real router against the in-memory adapters (design
//! 0524fc95, car 1).
//!
//! What this pins:
//!
//! 1. **Eight regions, every one carrying `count`, `state` and `trend`**
//!    — the shape the map (car 2) and `boss orient` both read, so the
//!    yard, the CLI and the map answer with one voice.
//! 2. **The judgements are the yard's own.** A train the status read
//!    already calls blocked is the track's trouble here too — one
//!    predicate, not a second copy.
//! 3. **The window is a query parameter** (`window=48h`, default 24h),
//!    refused with a 400 when it cannot be read rather than silently
//!    answering the default.
//! 4. **A denied caller gets an empty, well-formed map**, not a 403 and
//!    not a false-empty — the same read gate every queue surface keeps.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepId, StepStatus, Subject};
use boss_core::partition::Partition;
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::cadence::{CadenceRepository, CadenceRuleRow, InMemoryCadence};
use boss_jobs::delivery::{DeliveryPolicyRepository, InMemoryDeliveryPolicy};
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::regions::REGIONS;
use boss_jobs::{InMemoryJobs, JobsRepository};
use boss_policy_client::types::{AccessTier, User};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use chrono::{DateTime, NaiveDate, Utc};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const NOW: &str = "2026-09-19T12:00:00Z";

#[tokio::test]
async fn shop_floor_reports_registered_account_slots_by_model_class() {
    use boss_core::actor::ActorId;
    use boss_core::publish::PublishMode;
    use boss_core::publisher::EventStamp;
    use boss_jobs::agents::{AgentsRegistry, InMemoryAgents};
    use boss_jobs::pools::{InMemoryPools, PoolRegistry};

    let actor = ActorId::Automation("yard-regions-test".into());
    let agents = Arc::new(InMemoryAgents::new());
    let agent = |id: &str, class: &str| {
        serde_json::from_value(json!({
            "id": id, "display_name": id, "default_model": "opus-5-5", "model_class": class
        }))
        .unwrap()
    };
    agents
        .publish(
            &[
                agent("agent-claude", "opus"),
                agent("agent-claude-b", "opus"),
                agent("agent-codex", "sol"),
            ],
            PublishMode::InsertIfAbsent,
            &EventStamp::new("jobs", actor.clone()),
        )
        .await
        .unwrap();
    let pools = Arc::new(InMemoryPools::default());
    for (name, amount, draws) in [
        ("account:anthropic:one", "3", vec!["agent-claude"]),
        ("account:anthropic:two", "2", vec!["agent-claude-b"]),
        ("account:openai:one", "4", vec!["agent-codex"]),
        ("account:openai:idle", "9", vec![]),
        ("robots:opus", "6", vec![]),
        ("robots:sol", "8", vec![]),
    ] {
        pools
            .publish_declared(
                serde_json::from_value(json!({
                    "name": name, "version": 1, "status": "active", "unit": "slot",
                    "kind": "flow", "shape": "capacity", "draws": draws,
                    "capacity": {"state": "configured", "amount": amount},
                }))
                .unwrap(),
                &actor,
                t(NOW),
            )
            .await
            .unwrap();
    }
    let policy = FakePolicyClient::builder()
        .allow("operator", Action::Read, Resource::job(), Scope::All)
        .allow("sales", Action::Read, Resource::job(), Scope::Self_)
        .build();
    let bus = RecordingEventBus::new();
    let app = router(JobsApiState {
        agent_budget: Some(Arc::new(boss_jobs::agent_budget::BudgetDoor {
            agents,
            runs: Arc::new(boss_jobs::agent_runs::InMemoryAgentRuns::new(vec![])),
        })),
        pools: Some(pools),
        ..JobsApiState::minimal(
            Arc::new(InMemoryJobs::new()),
            bus.clone(),
            DomainPublisher::new(bus, "jobs"),
            Arc::new(policy),
            fixture_clock(t(NOW)),
        )
    });
    for (role, expected) in [
        (
            "operator",
            vec![("opus account slots", 5.0), ("sol account slots", 4.0)],
        ),
        ("sales", vec![]),
    ] {
        let (status, map) = get(&app, role, "/api/yard/regions").await;
        assert_eq!(status, StatusCode::OK);
        let floor = map["regions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "shop-floor")
            .unwrap();
        let slot_kpis: Vec<_> = floor["kpi"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|kpi| {
                let name = kpi["name"].as_str()?;
                name.ends_with(" account slots")
                    .then(|| (name, kpi["value"].as_f64().unwrap()))
            })
            .collect();
        assert_eq!(slot_kpis, expected, "account slot KPIs for {role}");
    }
}

fn t(rfc3339: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(rfc3339).unwrap().into()
}

fn user_header(role: &str) -> String {
    serde_json::to_string(&User {
        id: "emp-david".to_string(),
        role: role.to_string(),
        access_tier: AccessTier::User,
        territory_account_ids: Vec::new(),
        direct_report_ids: Vec::new(),
        department: Some("it".to_string()),
    })
    .expect("a User always serialises")
}

fn depth_rule() -> CadenceRuleRow {
    CadenceRuleRow {
        name: "train-board-on-dock-depth".into(),
        verb: "board".into(),
        basis: "queue-depth".into(),
        every_minutes: None,
        at_times: None,
        min_dock_depth: Some(4),
        cooldown_minutes: Some(120),
        cadence: None,
        anchor_date: None,
        business_calendar: None,
    }
}

/// The loading-dock row in miniature — the same shape
/// `yard_status_http.rs` wires, so the dock region reads the row the
/// handler reads in production.
fn dock_station_row() -> boss_jobs::StationSpec {
    let mut s = boss_jobs::StationSpec::draft(
        "loading-dock",
        "Loading dock — parked ship-a-change cars",
        boss_jobs::StationKind::Group,
        boss_jobs::station_queue::StationPredicate {
            kind: Some("ship-a-change".into()),
            status: Some(JobStatus::Open),
            metadata_present: vec!["branch".into()],
            metadata_absent: vec!["train".into()],
            step: Some(boss_jobs::station_queue::StepMatch {
                slug: Some("review".into()),
                status_in: vec![StepStatus::Ready, StepStatus::Active],
                metadata_unmarked: vec!["hold".into()],
                ..Default::default()
            }),
            ..Default::default()
        },
        t(NOW),
    );
    s.status = boss_jobs::registry::WorkflowStatus::Active;
    s
}

/// A station every ready TASK lands on, whoever's packet it is — the
/// shape of the live `q.platform-admin.task`, which is where receiving
/// and marshalling counted the same packets (design 62de32ae decision 4).
fn task_station_row() -> boss_jobs::StationSpec {
    let mut s = boss_jobs::StationSpec::draft(
        "q.platform-admin.task",
        "Ready tasks",
        boss_jobs::StationKind::Constraint,
        boss_jobs::station_queue::StationPredicate {
            status: Some(JobStatus::Open),
            step: Some(boss_jobs::station_queue::StepMatch {
                kind: Some("task".into()),
                status_in: vec![StepStatus::Ready],
                ..Default::default()
            }),
            ..Default::default()
        },
        t(NOW),
    );
    s.status = boss_jobs::registry::WorkflowStatus::Active;
    s
}

/// The app with the platform protocols in its workflow registry — so the
/// inbound kinds can be named — and the task station beside the dock.
fn app_with_intake() -> (axum::Router, Arc<InMemoryJobs>) {
    app_with_intake_and(None)
}

/// [`app_with_intake`] with the agents registry wired (backlog
/// 8e9d3723): the top board reads which holders are agents off it.
fn app_with_intake_and(
    agent_budget: Option<Arc<boss_jobs::agent_budget::BudgetDoor>>,
) -> (axum::Router, Arc<InMemoryJobs>) {
    app_with_intake_seeding(agent_budget, Vec::new())
}

/// [`app_with_intake_and`] with further protocol rows in the registry —
/// a protocol a test's packets are pinned to.
fn app_with_intake_seeding(
    agent_budget: Option<Arc<boss_jobs::agent_budget::BudgetDoor>>,
    extra: Vec<boss_jobs::registry::WorkflowSpec>,
) -> (axum::Router, Arc<InMemoryJobs>) {
    let policy_client: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("operator", Action::Read, Resource::job(), Scope::All)
            // A NARROWED scope — its own packets only (backlog 57326714).
            .allow("sales", Action::Read, Resource::job(), Scope::Self_)
            .build(),
    );
    app_with_intake_under(agent_budget, extra, policy_client)
}

/// [`app_with_intake_seeding`] judged by a policy the test holds, so a
/// grant can change between two reads of one caller.
fn app_with_intake_under(
    agent_budget: Option<Arc<boss_jobs::agent_budget::BudgetDoor>>,
    extra: Vec<boss_jobs::registry::WorkflowSpec>,
    policy_client: Arc<dyn PolicyClient>,
) -> (axum::Router, Arc<InMemoryJobs>) {
    let jobs = Arc::new(InMemoryJobs::new());
    let kinds = Arc::new(boss_jobs::InMemoryWorkflows::for_fixture());
    for spec in boss_jobs::registry::seedable_platform_workflows()
        .into_iter()
        .chain(extra)
    {
        kinds.seed(spec).expect("seed platform kind");
    }
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let stations = Arc::new(boss_jobs::InMemoryStations::new());
    stations
        .seed(dock_station_row())
        .expect("seed the dock row");
    stations
        .seed(task_station_row())
        .expect("seed the task station");
    let state = JobsApiState {
        stations: Some(stations),
        kind_registry: Some(kinds as Arc<dyn boss_jobs::WorkflowRegistry>),
        agent_budget,
        ..JobsApiState::minimal(
            jobs.clone(),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy_client,
            fixture_clock(t(NOW)),
        )
    };
    (router(state), jobs)
}

fn fixture_clock(now: DateTime<Utc>) -> Arc<dyn boss_clock_client::ClockClient> {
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
    ))
}

/// An open backlog-item as the protocol admits one: `filed` (its
/// trigger) completed, then `triage` — completed or still ready — and,
/// once triaged, `build` ready.
async fn backlog_item(jobs: &InMemoryJobs, n: u32, triaged: bool) -> JobId {
    backlog_item_ranked(jobs, n, triaged, Priority::Standard, None, Partition::Real).await
}

/// [`backlog_item`] admitted at a priority, an instant and a partition —
/// all three fixed at admission, so they are set on the row it is
/// created with.
async fn backlog_item_ranked(
    jobs: &InMemoryJobs,
    n: u32,
    triaged: bool,
    priority: Priority,
    opened_at: Option<&str>,
    partition: Partition,
) -> JobId {
    let id = Uuid::from_u128(0xB0B0_0000_0000_0000_0000_0000_0000_0000 + u128::from(n)).to_string();
    let item = Job {
        priority,
        opened_at: opened_at.map(t),
        partition,
        ..job(
            "backlog-item",
            &id,
            &format!("item {n}"),
            JobStatus::Open,
            json!({}),
        )
    };
    jobs.create_job_at(&item, t(NOW), &[]).await.unwrap();
    let mut filed = step(&item.id, "filed", "filed", StepStatus::Completed, json!({}));
    filed.kind = boss_jobs::regions::TRIGGER_STEP_KIND.into();
    let triage_status = if triaged {
        StepStatus::Completed
    } else {
        StepStatus::Ready
    };
    let mut steps = vec![
        filed,
        step(&item.id, "triage", "triage", triage_status, json!({})),
    ];
    if triaged {
        steps.push(step(
            &item.id,
            "build",
            "build",
            StepStatus::Ready,
            json!({}),
        ));
    }
    for s in steps {
        jobs.add_step_at(&s, t(NOW), &[]).await.unwrap();
    }
    item.id
}

/// THE PARTITION, END TO END (design 62de32ae decision 4): two
/// backlog-items standing at the one task station — one waiting on its
/// triage, one triaged and waiting on its build — are one packet in
/// receiving and one in marshalling, and the two borders out of the pair
/// wait on one each. Before, both regions counted both, and the world's
/// "waiting at the borders" summed the overlap.
#[tokio::test]
async fn a_packet_is_in_receiving_or_marshalling_and_never_both() {
    let (app, jobs) = app_with_intake();
    backlog_item(&jobs, 1, false).await;
    backlog_item(&jobs, 2, true).await;
    let (status, v) = get(&app, "operator", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let receiving = region(&v, "receiving");
    assert_eq!(receiving["count"], 1, "{receiving}");
    let marshalling = region(&v, "marshalling");
    assert_eq!(marshalling["count"], 1, "{marshalling}");

    let (status, b) = get(&app, "operator", "/api/yard/borders").await;
    assert_eq!(status, StatusCode::OK, "{b}");
    let waiting = |from: &str, to: &str| {
        b["borders"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["from"] == from && x["to"] == to)
            .map(|x| x["waiting"].clone())
            .unwrap_or_else(|| panic!("no border {from} -> {to} in {b}"))
    };
    assert_eq!(waiting("receiving", "marshalling"), 1);
    assert_eq!(waiting("marshalling", "shop-floor"), 1);
}

/// A CACHED MAP IS NEVER SERVED ACROSS A SCOPE (design 7b8ed079, car 2).
/// Until the membership replay was retired, the shared map's cache key
/// also bound the replay's census of the caller's authorized packets —
/// an authorization guard, not only a projection binding. What replaces
/// it is the scope the policy grants on THIS read, re-asked on every
/// call and written into the key. The pair is ONE caller, the same
/// identity byte for byte, before and after its grant narrows to its own
/// packets: the second read must be built under the narrowed scope,
/// never handed the full-scope reading cached a moment earlier, which
/// still counts a packet the caller may no longer read.
#[tokio::test]
async fn a_cached_map_is_never_served_across_a_narrowed_scope() {
    use boss_policy_client::{InMemoryPolicy, PolicyRepository, PolicyRule, UserOverride};
    let repo = Arc::new(InMemoryPolicy::new());
    repo.upsert_rule(
        &PolicyRule::new("operator", Resource::job(), Action::Read, Scope::All),
        "fixture",
    )
    .await
    .unwrap();
    let policy: Arc<dyn PolicyClient> = Arc::new(FakePolicyClient::from_repository(repo.clone()));
    let (app, jobs) = app_with_intake_under(None, Vec::new(), policy);
    backlog_item(&jobs, 1, false).await;
    // The second item is someone else's: a narrowed scope cannot read it.
    let id = Uuid::from_u128(0xB0B0_0000_0000_0000_0000_0000_0000_0002).to_string();
    let theirs = Job {
        owner_id: "emp-other".into(),
        ..job("backlog-item", &id, "item 2", JobStatus::Open, json!({}))
    };
    jobs.create_job_at(&theirs, t(NOW), &[]).await.unwrap();
    let mut filed = step(
        &theirs.id,
        "filed",
        "filed",
        StepStatus::Completed,
        json!({}),
    );
    filed.kind = boss_jobs::regions::TRIGGER_STEP_KIND.into();
    for s in [
        filed,
        step(&theirs.id, "triage", "triage", StepStatus::Ready, json!({})),
    ] {
        jobs.add_step_at(&s, t(NOW), &[]).await.unwrap();
    }

    let (status, full) = get(&app, "operator", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK, "{full}");
    assert_eq!(
        region(&full, "receiving")["count"],
        2,
        "the control: the full scope counts both items"
    );

    repo.upsert_user_override(
        &UserOverride {
            id: "narrowed".into(),
            user_id: "emp-david".into(),
            resource: Resource::job(),
            action: Action::Read,
            scope: Scope::Self_,
            reason: "the grant narrows between two reads".into(),
            expires_at: None,
        },
        "fixture",
    )
    .await
    .unwrap();
    let (status, narrowed) = get(&app, "operator", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK, "{narrowed}");
    assert_eq!(
        region(&narrowed, "receiving")["count"],
        1,
        "the same caller under a narrower scope was served the full scope's cached map: {}",
        region(&narrowed, "receiving")
    );
}

/// A CACHED MAP IS NEVER SERVED ACROSS THE SET ITS SCOPE ADMITS (review
/// run 94784c1a of car dc7a2a00, F1). The scope in the key is not the
/// whole authorization binding: a narrowed scope (`OwnerIs`, `OwnerIn`,
/// `AccountIn`) admits a SET of packets, and the set changes while the
/// scope stays byte-for-byte the same. One caller, one unchanged
/// `OwnerIs` scope; a packet it owned is reassigned to someone else
/// between two reads. The second read must be keyed on the new set and
/// built afresh — never handed the cached map that still counts, and
/// describes, a packet the caller may no longer read. Red on bede6e3c,
/// where the key bound the scope alone and served 2 where 1 is right.
#[tokio::test]
async fn a_packet_reassigned_away_is_not_served_from_the_cache() {
    let (app, jobs) = app_with_intake_seeding(None, Vec::new());
    backlog_item(&jobs, 1, false).await;
    let second = backlog_item(&jobs, 2, false).await;
    let (status, before) = get(&app, "sales", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK, "{before}");
    assert_eq!(
        region(&before, "receiving")["count"],
        2,
        "the control: the caller owns both items"
    );
    let mut theirs = jobs.get_job(&second).await.unwrap().unwrap();
    theirs.owner_id = "emp-other".into();
    jobs.update_job(&theirs).await.unwrap();
    let (status, after) = get(&app, "sales", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK, "{after}");
    assert_eq!(
        region(&after, "receiving")["count"],
        1,
        "the caller was served a cached map counting a packet it no longer owns: {}",
        region(&after, "receiving")
    );
}

/// Backlog 4db21aaf drew every station STALE on the map while the
/// membership projection's generation was stale — for eight days from
/// 2026-10-30 each had drawn `unknown`. Design 7b8ed079 car 1 ends the
/// dependence instead: the map counts each station over the step record
/// in its own pass, with no generation wired at all, and none is drawn
/// stale or unjudged (b3572a26).
#[tokio::test]
async fn every_station_on_the_map_is_judged_with_no_membership_generation() {
    let (app, _jobs) = app_with_intake();
    let (status, body) = get(&app, "operator", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stations: Vec<&serde_json::Value> = body["regions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["name"] == "marshalling")
        .flat_map(|r| r["machines"].as_array().unwrap())
        .filter(|m| m["id"].as_str().unwrap().starts_with("station:"))
        .collect();
    assert!(
        !stations.is_empty(),
        "the premise: stations are drawn: {body}"
    );
    for station in &stations {
        assert!(
            !matches!(station["state"].as_str(), Some("stale" | "unknown")),
            "every station is judged on its counted flow: {station}"
        );
        let why = station["why"].as_str().unwrap();
        assert!(!why.contains("membership projection"), "{why}");
    }
    assert_eq!(
        body["machines"]["stale"].as_u64().unwrap_or(0),
        0,
        "{}",
        body["machines"]
    );
}

/// A STATION THAT SERVED NOTHING, JUDGED ON WHO OWNS WHAT STANDS THERE,
/// END TO END (backlog 6254e602). Live on 2026-10-17 the region read
/// troubled (not draining) on a station whose five steps waited on
/// emp-david: red, for a wait on its named owner. Through the HTTP read —
/// the packet's pinned protocol from the registry, the step's recorded
/// ready flip from the queue-age read — a step an hour into the 24h its
/// protocol declares is attention naming its owner; the same step two
/// days old is past its bound and still troubled.
#[tokio::test]
async fn a_step_waiting_on_its_named_owner_reads_attention_inside_its_bound_and_troubled_past_it() {
    let mut bounded = boss_jobs::registry::WorkflowSpec::platform_seed(
        "bounded-question",
        "A question with a declared bound",
        // Not `platform`: a platform kind is inbound, and an inbound
        // packet nothing has taken in is receiving's, not marshalling's.
        "operations",
        vec!["custom".into()],
        vec![boss_jobs::registry::StepSpec {
            title: "answer".into(),
            duration_hours: Some(24.0),
            ..Default::default()
        }],
    );
    // The version the fixture's packets are pinned to.
    bounded.version = 16;
    for (ready_at, state) in [
        ("2026-09-19T11:00:00Z", "attention"),
        ("2026-09-17T11:00:00Z", "troubled"),
    ] {
        let (app, jobs) = app_with_intake_seeding(None, vec![bounded.clone()]);
        let id = Uuid::from_u128(0x6254_e602_0000_0000_0000_0000_0000_0001).to_string();
        let packet = job(
            "bounded-question",
            &id,
            "a question for David",
            JobStatus::Open,
            json!({}),
        );
        jobs.create_job_at(&packet, t(ready_at), &[]).await.unwrap();
        let mut answer = step(
            &packet.id,
            "answer",
            "answer",
            StepStatus::Ready,
            json!({"authority_role": "platform-admin"}),
        );
        answer.assignee_id = Some("emp-david".into());
        jobs.add_step_at(&answer, t(ready_at), &[]).await.unwrap();
        let (status, v) = get(&app, "operator", "/api/yard/regions").await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let m = region(&v, "marshalling");
        assert_eq!(m["count"], 1, "{m}");
        assert_eq!(m["state"], state, "{m}");
        let why = m["why"].as_str().unwrap_or_default();
        assert!(
            why.contains("q.platform-admin.task") && why.contains("emp-david"),
            "the station and the owner are named: {m}"
        );
        if state == "troubled" {
            assert!(why.contains("past its 24h bound"), "{m}");
        }
    }
}

/// A FAILED ONSET READ NAMES THE READ, NOT THE RECORD (backlog 35d29890,
/// from landed-review 5e2e42aa of car ba03b95e). The handler read the
/// queue-age rows with `.ok()`, so when that read failed every standing
/// step said "its ready instant is not on the record" — the troubled
/// verdict right, its stated cause wrong (CLAUDE.md, "a verdict must name
/// what failed"). The same owned step an hour into its 24h bound, with
/// the queue-age read failing, is troubled for THAT reason, the error
/// carried through.
#[tokio::test]
async fn a_failed_queue_age_read_is_named_as_the_cause_not_the_record() {
    let mut bounded = boss_jobs::registry::WorkflowSpec::platform_seed(
        "bounded-question",
        "A question with a declared bound",
        "operations",
        vec!["custom".into()],
        vec![boss_jobs::registry::StepSpec {
            title: "answer".into(),
            duration_hours: Some(24.0),
            ..Default::default()
        }],
    );
    bounded.version = 16;
    let ready_at = "2026-09-19T11:00:00Z";
    let (app, jobs) = app_with_intake_seeding(None, vec![bounded]);
    let id = Uuid::from_u128(0x35d2_9890_0000_0000_0000_0000_0000_0001).to_string();
    let packet = job(
        "bounded-question",
        &id,
        "a question for David",
        JobStatus::Open,
        json!({}),
    );
    jobs.create_job_at(&packet, t(ready_at), &[]).await.unwrap();
    let mut answer = step(
        &packet.id,
        "answer",
        "answer",
        StepStatus::Ready,
        json!({"authority_role": "platform-admin"}),
    );
    answer.assignee_id = Some("emp-david".into());
    jobs.add_step_at(&answer, t(ready_at), &[]).await.unwrap();
    jobs.fail_queue_age();

    let (status, v) = get(&app, "operator", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let m = region(&v, "marshalling");
    assert_eq!(m["state"], "troubled", "{m}");
    let why = m["why"].as_str().unwrap_or_default();
    // No membership generation exists, and the map counts its flow
    // anyway, in its own pass (design 7b8ed079, car 1): the station
    // served nothing, and is judged on what stands there.
    assert_eq!(v["flow_as_of"], v["map_as_of"], "{v}");
    assert!(!why.contains("pending"), "no generation is awaited: {m}");
    assert!(
        why.contains("the queue-age read failed") && why.contains("injected by fail_queue_age"),
        "the failed read and its error are named: {m}"
    );
    assert!(
        !why.contains("not on the record"),
        "a failed read does not blame the record: {m}"
    );
}

/// RECEIVING READS PAST ITS PAGE (design 62de32ae decision 4): the
/// inbound read took ONE page of the handler's `MAX_LIMIT` (1000) and
/// counted what came back, so past it the count was a floor that did not
/// say it was one. One more untriaged item than a page holds is counted
/// in full — and the open-packet page the steps ride is a page too, so
/// the one past it is judged on steps read for it alone.
#[tokio::test]
async fn receiving_counts_every_inbound_packet_past_one_page() {
    const PAST_ONE_PAGE: u32 = 1001;
    let (app, jobs) = app_with_intake();
    for n in 0..PAST_ONE_PAGE {
        backlog_item(&jobs, n, false).await;
    }
    let (status, v) = get(&app, "operator", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let receiving = region(&v, "receiving");
    assert_eq!(receiving["count"], PAST_ONE_PAGE, "{receiving}");
}

/// WHO HAS LOOKED INTO AN ALARM (feedback 67ad35e5, design 1ef7c771): an
/// open packet naming an alarmed station is that station's plan. Read on
/// `sensors`, the card the handler replaces AFTER the regions pass, so a
/// join made too early fails here. A caller who reads only some packets
/// is told nothing, never that no plan was found.
#[tokio::test]
async fn an_alarmed_station_carries_the_plan_an_open_packet_names_for_it() {
    let (app, jobs) = app_with_intake();
    let id = "a1a40000-0000-4000-8000-000000000067";
    let plan = job(
        "backlog-item",
        id,
        "the sensors cannot be read",
        JobStatus::Open,
        json!({
            "alarm_region": "sensors",
            "owner": "agent-claude",
            "eta_utc": "2026-09-19T14:00:00Z",
        }),
    );
    jobs.create_job_at(&plan, t(NOW), &[]).await.unwrap();

    let (status, v) = get(&app, "operator", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let sensors = region(&v, "sensors");
    assert_eq!(sensors["state"], "troubled", "{sensors}");
    assert_eq!(
        sensors["plan"],
        json!({
            "plans": 1,
            "packet": id,
            "owner": "agent-claude",
            "eta_utc": "2026-09-19T14:00:00Z",
            "eta_ok": true,
        })
    );
    assert!(region(&v, "arrivals").get("plan").is_none(), "{v}");

    let (_, narrowed) = get(&app, "sales", "/api/yard/regions").await;
    assert!(region(&narrowed, "sensors").get("plan").is_none());
}

/// A PLAN ON A DELIVERY-LINE PACKET COUNTS (a7f94c8e): a garage alarm is a
/// car's failed gate, so its plan is written on the car or the gate-run.
#[tokio::test]
async fn a_plan_on_a_car_or_a_gate_run_counts_and_a_misnamed_station_is_said() {
    let (app, jobs) = app_with_intake();
    let ids = [
        (
            "ship-a-change",
            "a1a40000-0000-4000-8000-000000000068",
            "sensors",
        ),
        (
            "gate-run",
            "a1a40000-0000-4000-8000-000000000069",
            "sensors",
        ),
        (
            "pr-train",
            "a1a40000-0000-4000-8000-00000000006a",
            "sensors",
        ),
        (
            "ship-a-change",
            "a1a40000-0000-4000-8000-00000000006b",
            "sensor",
        ),
    ];
    for (kind, id, named) in ids {
        let j = job(
            kind,
            id,
            "carries a plan",
            JobStatus::Open,
            json!({ "alarm_region": named, "owner": "a", "eta_utc": "2026-09-19T14:00Z" }),
        );
        jobs.create_job_at(&j, t(NOW), &[]).await.unwrap();
    }
    let (_, v) = get(&app, "operator", "/api/yard/regions").await;
    let plan = &region(&v, "sensors")["plan"];
    assert_eq!(
        (&plan["plans"], &plan["eta_ok"]),
        (&json!(3), &json!(true)),
        "{v}"
    );
    assert_eq!(
        v["plans_unplaced"],
        json!([{ "packet": ids[3].1, "alarm_region": "sensor" }])
    );
    let (_, narrowed) = get(&app, "sales", "/api/yard/regions").await;
    assert!(narrowed.get("plans_unplaced").is_none(), "{narrowed}");
}

/// EVERY OPEN PLAN COUNTS, HOWEVER MANY NEWER PACKETS STAND OPEN (review
/// 99f079cd F1 of car f5fbf6b5): the map's gate-runs are one page of 400
/// and its cars one of 1000, and a plan past either read as "not looked
/// into".
#[tokio::test]
async fn a_plan_older_than_a_page_of_open_packets_still_counts() {
    let (app, jobs) = app_with_intake();
    let past = "2026-09-19T11:00:00Z";
    for (n, (kind, newer)) in [("gate-run", 400), ("ship-a-change", 1000), ("pr-train", 60)]
        .into_iter()
        .enumerate()
    {
        let space = (n as u128 + 1) << 64;
        let id = |m: u128| Uuid::from_u128(space + m).to_string();
        let plan = job(
            kind,
            &id(newer),
            "an old packet carries the plan",
            JobStatus::Open,
            json!({ "alarm_region": "sensors", "eta_utc": "2026-09-19T14:00Z" }),
        );
        jobs.create_job_at(&plan, t(past), &[]).await.unwrap();
        for m in 0..newer {
            let other = job(kind, &id(m), "a newer one", JobStatus::Open, json!({}));
            jobs.create_job_at(&other, t(NOW), &[]).await.unwrap();
        }
    }
    let (status, v) = get(&app, "operator", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let sensors = region(&v, "sensors");
    assert_eq!(sensors["state"], "troubled", "{sensors}");
    assert_eq!(sensors["plan"]["plans"], 3, "{sensors}");
}

/// A PLAN READ THAT FAILED IS ABSENT, NEVER ZERO: the page says "plan not
/// read" for an absent plan and "no plan found" for a zero. So it is
/// when the kinds a plan may stand on could not be read.
#[tokio::test]
async fn an_unread_plan_is_absent_and_not_a_zero() {
    let (failing, jobs) = app_with_intake();
    jobs.fail_jobs_list("backlog-item", 0);
    let (no_registry, _) = app();
    for app in [failing, no_registry] {
        let (status, v) = get(&app, "operator", "/api/yard/regions").await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let sensors = region(&v, "sensors");
        assert_eq!(sensors["state"], "troubled", "{sensors}");
        assert!(sensors.get("plan").is_none(), "{sensors}");
    }
}

/// THE CROSSING INTO MARSHALLING IS THE INTAKE, END TO END (design
/// 62de32ae, car C). A backlog-item triaged this morning and CLOSED on
/// that act is one crossing of receiving -> marshalling, stamped at its
/// triage — which the handler can only see if it reads the steps of a
/// CLOSED inbound row, not just the open ones (it read none of them,
/// and the rail counted closures instead).
#[tokio::test]
async fn a_closed_packets_intake_is_a_crossing_into_marshalling() {
    let (app, jobs) = app_with_intake();
    let id = Uuid::from_u128(0xC105_0000_0000_0000_0000_0000_0000_0001).to_string();
    let item = job(
        "backlog-item",
        &id,
        "triaged and closed",
        JobStatus::Closed,
        json!({ "closed_at": "2026-09-19T10:00:00Z" }),
    );
    jobs.create_job_at(&item, t(NOW), &[]).await.unwrap();
    let mut filed = step(&item.id, "filed", "filed", StepStatus::Completed, json!({}));
    filed.kind = boss_jobs::regions::TRIGGER_STEP_KIND.into();
    filed.completed_at = Some(t("2026-09-18T20:00:00Z"));
    let mut triage = step(
        &item.id,
        "triage",
        "triage",
        StepStatus::Completed,
        json!({}),
    );
    triage.completed_at = Some(t("2026-09-19T08:00:00Z"));
    for s in [filed, triage] {
        jobs.add_step_at(&s, t(NOW), &[]).await.unwrap();
    }

    let (status, b) = get(&app, "operator", "/api/yard/borders").await;
    assert_eq!(status, StatusCode::OK, "{b}");
    let rail = b["borders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["from"] == "receiving" && x["to"] == "marshalling")
        .unwrap_or_else(|| panic!("no receiving -> marshalling rail in {b}"));
    assert_eq!(rail["rate"]["samples"], 1, "{rail}");
    assert_eq!(
        rail["last_crossed"], "2026-09-19T08:00:00+00:00",
        "stamped at the intake, not the close: {rail}"
    );
    assert_eq!(rail["waiting"], 0, "a closed packet stands nowhere: {rail}");
}

fn app() -> (axum::Router, Arc<InMemoryJobs>) {
    let jobs = Arc::new(InMemoryJobs::new());
    let policy_client: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("operator", Action::Read, Resource::job(), Scope::All)
            // The estate registry's own question (`/api/estate/nodes`),
            // which the operator's shipped grant answers (backlog 0964ba80).
            .allow("operator", Action::Read, Resource::estate(), Scope::All)
            // A NARROWED scope — its own packets only (backlog 070de88c).
            .allow("sales", Action::Read, Resource::job(), Scope::Self_)
            // EVERY packet, and no Read on the estate (backlog 0964ba80).
            .allow("packets-only", Action::Read, Resource::job(), Scope::All)
            .build(),
    );
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let cadence: Arc<dyn CadenceRepository> = Arc::new(InMemoryCadence::new(vec![depth_rule()]));
    let delivery: Arc<dyn DeliveryPolicyRepository> = Arc::new(InMemoryDeliveryPolicy::new(vec![]));
    let stations = Arc::new(boss_jobs::InMemoryStations::new());
    let dock = dock_station_row();
    stations.seed(dock).expect("seed the dock row");
    let state = JobsApiState {
        stations: Some(stations),
        cadence: Some(cadence),
        delivery: Some(delivery),
        ..JobsApiState::minimal(
            jobs.clone(),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy_client,
            Arc::new(boss_clock_client::FixedClockClient::new(
                boss_clock_client::ClockNow {
                    now: t(NOW),
                    simulated: false,
                    epoch_start: None,
                    epoch_end: None,
                    paused: false,
                    restart_in_progress: false,
                    warp_factor: None,
                },
            )),
        )
    };
    (router(state), jobs)
}

fn job(kind: &str, id: &str, title: &str, status: JobStatus, metadata: Value) -> Job {
    Job {
        id: JobId::from_uuid(Uuid::parse_str(id).unwrap()),
        workflow_version: 16,
        status,
        closed_on: (status == JobStatus::Closed)
            .then(|| NaiveDate::from_ymd_opt(2026, 9, 19).unwrap()),
        metadata,
        ..Job::new(
            kind,
            Subject::new("custom", "s"),
            title,
            "emp-david",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 9, 19).unwrap(),
        )
    }
}

fn step(job_id: &JobId, slug: &str, title: &str, status: StepStatus, metadata: Value) -> Step {
    let mut s = Step::new(*job_id, "task", title, 0);
    s.id = StepId::new();
    s.spec_slug = Some(slug.into());
    s.status = status;
    s.metadata = metadata;
    s
}

/// A red PR train in transit, a parked car on the dock, and an arrival
/// this morning.
async fn seed(jobs: &InMemoryJobs) {
    let now = t(NOW);
    let train = job(
        "pr-train",
        "11111111-1111-1111-1111-111111111111",
        "train #470",
        JobStatus::Open,
        json!({ "boarded_jobs": ["33333333-3333-3333-3333-333333333333"] }),
    );
    jobs.create_job_at(&train, now, &[]).await.unwrap();
    for s in [
        step(
            &train.id,
            "collect",
            "Collect what is ready to board",
            StepStatus::Completed,
            json!({ "completed_at": "2026-09-19T11:00:00Z" }),
        ),
        step(
            &train.id,
            "pr",
            "Open the batched PR",
            StepStatus::Completed,
            json!({ "completed_at": "2026-09-19T11:00:00Z" }),
        ),
        step(
            &train.id,
            "ci",
            "CI verdict",
            StepStatus::Completed,
            json!({ "completed_at": "2026-09-19T11:20:00Z", "result": "failing" }),
        ),
        step(
            &train.id,
            "merged",
            "Merged into main",
            StepStatus::Ready,
            json!({}),
        ),
    ] {
        jobs.add_step_at(&s, now, &[]).await.unwrap();
    }

    let car = job(
        "ship-a-change",
        "22222222-2222-2222-2222-222222222222",
        "A fix",
        JobStatus::Open,
        json!({ "branch": "fix/a" }),
    );
    jobs.create_job_at(&car, now, &[]).await.unwrap();
    for s in [
        step(
            &car.id,
            "gate",
            "Green, and observed working",
            StepStatus::Completed,
            json!({ "completed_at": "2026-09-19T10:00:00Z" }),
        ),
        step(
            &car.id,
            "review",
            "Open for review",
            StepStatus::Ready,
            json!({}),
        ),
    ] {
        jobs.add_step_at(&s, now, &[]).await.unwrap();
    }

    let arrived = job(
        "pr-train",
        "44444444-4444-4444-4444-444444444444",
        "train #469",
        JobStatus::Closed,
        json!({ "outcome": "arrived", "closed_at": "2026-09-19T09:00:00Z", "boarded_jobs": ["x"] }),
    );
    jobs.create_job_at(&arrived, now, &[]).await.unwrap();
}

async fn get(app: &axum::Router, role: &str, uri: &str) -> (StatusCode, Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(uri)
                .header("x-boss-user", user_header(role))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    (status, v)
}

fn region<'a>(v: &'a Value, name: &str) -> &'a Value {
    v["regions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == name)
        .unwrap_or_else(|| panic!("no region {name} in {v}"))
}

#[tokio::test]
async fn the_read_answers_every_region_each_with_count_state_and_trend() {
    let (app, jobs) = app();
    seed(&jobs).await;
    let (status, v) = get(&app, "operator", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let names: Vec<&str> = v["regions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, REGIONS);
    for r in v["regions"].as_array().unwrap() {
        for key in ["count", "state", "trend", "why"] {
            assert!(r.get(key).is_some(), "{} lacks {key}: {r}", r["name"]);
        }
        for key in ["metric", "unit", "current", "previous"] {
            assert!(
                r["trend"].get(key).is_some(),
                "{} trend lacks {key}: {r}",
                r["name"]
            );
        }
    }
    assert_eq!(v["window_hours"], 24);
    assert_eq!(v["now"], NOW);

    // The red-PR train is under its gate, not yet merged — so it stands
    // at the GATES (design e765b3fc §2a, car R1), and the yard's own
    // block reading troubles the gates, where it is drawn. The track,
    // which holds merged trains, is empty.
    // Its gate has already judged it, so it needs no bay and waits in no
    // line: it stands as the third figure, `judged` (backlog bce67f09) —
    // not in the bays, and not in the line (357fe1da).
    let gates = region(&v, "gates");
    assert_eq!(gates["count"], 0, "{gates}");
    assert!(gates.get("waiting").is_none(), "{gates}");
    assert_eq!(gates["judged"], 1, "{gates}");
    assert_eq!(gates["state"], "troubled");
    assert!(
        gates["why"].as_str().unwrap().contains("train #470"),
        "{gates}"
    );
    let track = region(&v, "track");
    assert_eq!(track["count"], 0, "{track}");
    assert_eq!(track["state"], "clear");
    // The dock: the station row read, one car parked, below the depth.
    let dock = region(&v, "dock");
    assert_eq!(dock["count"], 1);
    assert_eq!(dock["state"], "clear");
    assert_eq!(dock["bound"], 4);
    // Arrivals: one this morning; per day at a 24h window.
    let arrivals = region(&v, "arrivals");
    assert_eq!(arrivals["count"], 1);
    assert_eq!(arrivals["trend"]["current"], 1.0);
    // Receiving: no workflow registry is wired, so the inbound kinds
    // cannot be named — troubled and null, never an empty region.
    let receiving = region(&v, "receiving");
    assert_eq!(receiving["count"], Value::Null);
    assert_eq!(receiving["state"], "troubled");
    // WHO MOVED THE WORK (backlog 9ca41c08) rides every region downstream
    // of the shop floor as its last measure; with no workflow registry
    // wired the routes cannot be derived, and it says so rather than
    // reading as moved by nobody. Upstream regions do not carry it.
    for name in [
        "gates", "dock", "track", "shed", "arrivals", "garage", "publish",
    ] {
        let last = region(&v, name)["kpi"].as_array().unwrap().last().cloned();
        let last = last.unwrap_or_else(|| panic!("{name} carries no KPI"));
        assert_eq!(last["name"], "machine-moved", "{name}: {last}");
        assert_eq!(last["value"], Value::Null, "{name}: {last}");
        assert!(
            last["text"]
                .as_str()
                .unwrap()
                .contains("could not be derived"),
            "{name}: {last}"
        );
    }
    assert!(
        !receiving["kpi"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["name"] == "machine-moved"),
        "{receiving}"
    );
}

/// THE STUCK BLOCK RIDES THE SAME READ (backlog 4142d821, design
/// cf820810 car 2): one entry per third, in the operator surface's order,
/// computed here so the HUD and `boss orient` read it rather than
/// recompute it. With no workflow registry wired the intake cannot be
/// read, and the queue-management third says so in `unknown` — a floor,
/// never a confident zero.
#[tokio::test]
async fn the_read_carries_a_stuck_block_per_third_and_an_unread_intake_is_unknown() {
    let (app, jobs) = app();
    seed(&jobs).await;
    let (status, v) = get(&app, "operator", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let thirds: Vec<&str> = v["stuck"]
        .as_array()
        .unwrap_or_else(|| panic!("no stuck block: {v}"))
        .iter()
        .map(|t| t["third"].as_str().unwrap())
        .collect();
    assert_eq!(thirds, ["queue-management", "actors-building", "delivery"]);
    let queue = &v["stuck"][0];
    assert!(
        queue["unknown"].as_array().unwrap().iter().any(|u| u
            .as_str()
            .unwrap()
            .contains("inbound kinds could not be read")),
        "{queue}"
    );
    assert!(
        queue["regions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r == "receiving"),
        "{queue}"
    );
    // The parked car declares no edge and nothing has landed: delivery
    // has nothing stuck and nothing waiting.
    let delivery = &v["stuck"][2];
    assert_eq!(delivery["stuck"], 0, "{delivery}");
    assert_eq!(delivery["waiting"], 0, "{delivery}");
    assert_eq!(delivery["oldest_hours"], Value::Null, "{delivery}");
}

#[tokio::test]
async fn the_window_is_a_query_parameter_and_a_bad_one_is_refused() {
    let (app, jobs) = app();
    seed(&jobs).await;
    let (status, v) = get(&app, "operator", "/api/yard/regions?window=48h").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["window_hours"], 48);
    assert_eq!(region(&v, "arrivals")["trend"]["current"], 0.5);

    let (status, v) = get(&app, "operator", "/api/yard/regions?window=soon").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
}

#[tokio::test]
async fn a_denied_caller_gets_an_empty_well_formed_map() {
    let (app, jobs) = app();
    seed(&jobs).await;
    let (status, v) = get(&app, "guest", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["regions"].as_array().unwrap().len(), REGIONS.len());
    assert_eq!(region(&v, "track")["count"], 0);
    assert_eq!(v["outranks"], json!([]), "read, and empty: {v}");
}

/// WHAT OUTRANKS REGULAR ORDER, END TO END (backlog 74569e94, design
/// ea906603 Q1): the top board's first row rides the one regions read.
/// Of four open packets — urgent real, emergency real but newer, urgent
/// SIMULATED, standard real — the board lists the two real ones that
/// drain before standard, oldest first, each with the step it is at and
/// the station it stands at.
#[tokio::test]
async fn the_read_carries_what_outranks_regular_order_oldest_first() {
    let (app, jobs) = app_with_intake();
    let at = Some;
    backlog_item_ranked(
        &jobs,
        2,
        false,
        Priority::Emergency,
        at("2026-09-19T11:00:00Z"),
        Partition::Real,
    )
    .await;
    backlog_item_ranked(
        &jobs,
        1,
        true,
        Priority::Urgent,
        at("2026-09-18T09:00:00Z"),
        Partition::Real,
    )
    .await;
    backlog_item_ranked(
        &jobs,
        3,
        true,
        Priority::Urgent,
        at("2026-09-17T09:00:00Z"),
        Partition::Simulated,
    )
    .await;
    backlog_item(&jobs, 4, true).await;

    let (status, v) = get(&app, "operator", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let board = v["outranks"].as_array().expect("an answered board");
    let titles: Vec<&str> = board.iter().filter_map(|o| o["title"].as_str()).collect();
    assert_eq!(titles, ["item 1", "item 2"], "{v}");
    assert_eq!(board[0]["priority"], 800);
    assert_eq!(board[0]["kind"], "backlog-item");
    assert_eq!(board[0]["age_minutes"], 27 * 60);
    assert_eq!(board[0]["at"]["slug"], "build");
    assert_eq!(board[0]["stations"], json!(["q.platform-admin.task"]));
    assert_eq!(board[1]["priority"], 900);
    assert_eq!(board[1]["at"]["slug"], "triage");
}

/// The board READ narrows by the band, not by the legacy words
/// (backlog 9ca42fe5; review 7014e0c5 of car b1a0a277,
/// note_rank_readers_left). It asked the store for `emergency` and then
/// `urgent` by exact priority, so a packet at 750 — Critical, whose
/// `outranks_standard` flag is set — was never fetched and could not be
/// on OUTRANKS. A 650 is High, which carries no flag, and stays off.
#[tokio::test]
async fn the_read_carries_a_critical_number_and_not_a_high_one() {
    let (app, jobs) = app_with_intake();
    let number = |n: u16| Priority::try_from(n).expect("a priority");
    backlog_item_ranked(
        &jobs,
        1,
        true,
        number(750),
        Some("2026-09-18T09:00:00Z"),
        Partition::Real,
    )
    .await;
    backlog_item_ranked(
        &jobs,
        2,
        true,
        number(650),
        Some("2026-09-17T09:00:00Z"),
        Partition::Real,
    )
    .await;
    backlog_item_ranked(
        &jobs,
        3,
        true,
        Priority::Urgent,
        Some("2026-09-19T09:00:00Z"),
        Partition::Real,
    )
    .await;

    let (status, v) = get(&app, "operator", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let board = v["outranks"].as_array().expect("an answered board");
    let titles: Vec<&str> = board.iter().filter_map(|o| o["title"].as_str()).collect();
    assert_eq!(titles, ["item 1", "item 3"], "{v}");
    assert_eq!(board[0]["priority"], 750);
    assert_eq!(board[1]["priority"], 800);
}

#[tokio::test]
async fn stranded_builds_count_unassigned_active_steps_after_the_run_closed() {
    let (app, jobs) = app_with_intake();
    for (n, outcome, run_status, step_status, job_metadata, step_wait) in [
        (
            1,
            "refused",
            JobStatus::Closed,
            StepStatus::Active,
            json!({}),
            None,
        ),
        (
            2,
            "landed",
            JobStatus::Closed,
            StepStatus::Active,
            json!({}),
            None,
        ),
        (3, "", JobStatus::Open, StepStatus::Active, json!({}), None),
        (
            4,
            "landed",
            JobStatus::Closed,
            StepStatus::Active,
            json!({"completion_contract_design":{"design": Uuid::from_u128(100)}}),
            None,
        ),
        (
            5,
            "refused",
            JobStatus::Closed,
            StepStatus::Ready,
            json!({}),
            None,
        ),
        (
            6,
            "refused",
            JobStatus::Closed,
            StepStatus::Active,
            json!({"waiting_on": Uuid::from_u128(101)}),
            None,
        ),
        (
            7,
            "refused",
            JobStatus::Closed,
            StepStatus::Active,
            json!({}),
            Some(
                json!({"on":"packet","id":Uuid::from_u128(102),"since":NOW,"why":"awaiting review"}),
            ),
        ),
        (
            8,
            "landed",
            JobStatus::Closed,
            StepStatus::Active,
            json!({}),
            None,
        ),
        (
            9,
            "refused",
            JobStatus::Closed,
            StepStatus::Active,
            json!({}),
            None,
        ),
        (
            10,
            "refused",
            JobStatus::Closed,
            StepStatus::Active,
            json!({}),
            None,
        ),
        (
            11,
            "landed",
            JobStatus::Closed,
            StepStatus::Active,
            json!({}),
            None,
        ),
    ] {
        let item = Job {
            priority: Priority::Urgent,
            ..job(
                "backlog-item",
                &Uuid::from_u128(n).to_string(),
                "item",
                JobStatus::Open,
                job_metadata,
            )
        };
        let mut run = job(
            "agent-run",
            &Uuid::from_u128(1000 + n).to_string(),
            "run",
            run_status,
            json!({"packet": item.id.to_string(), "step": "build", "outcome": outcome}),
        );
        if n == 11 {
            run.metadata[boss_jobs::gate_handoff::KEY] = json!({
                "schema": boss_jobs::gate_handoff::SCHEMA,
                "run": run.id.to_string(),
                "gate_run": Uuid::from_u128(2001),
                "command": Uuid::from_u128(2002),
                "event_id": Uuid::from_u128(2003),
                "receipt_event_id": Uuid::from_u128(2004),
                "accepted_at": NOW,
                "accepted_by": "agent-claude",
            });
        }
        jobs.create_job_at(&item, t(NOW), &[]).await.unwrap();
        if n != 10 {
            jobs.create_job_at(&run, t(NOW), &[]).await.unwrap();
        }
        let handoff = match n {
            8 => Some(job(
                "gate-run",
                &Uuid::from_u128(2000 + n).to_string(),
                "gate",
                JobStatus::Open,
                json!({"agent_run": run.id.to_string()}),
            )),
            9 => Some(job(
                "agent-run",
                &Uuid::from_u128(2000 + n).to_string(),
                "new run",
                JobStatus::Open,
                json!({"packet": item.id.to_string(), "step": "build"}),
            )),
            _ => None,
        };
        if let Some(handoff) = handoff {
            jobs.create_job_at(&handoff, t(NOW), &[]).await.unwrap();
        }
        let mut metadata = json!({"agent_run": run.id.to_string()});
        if let Some(wait) = step_wait {
            metadata["waiting_on"] = wait;
        }
        let build = step(&item.id, "build", "Build", step_status, metadata);
        jobs.add_step_at(&build, t(NOW), &[]).await.unwrap();
    }

    let (status, map) = get(&app, "operator", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        map["stranded_builds"]["reading"],
        json!({"state": "read", "count": 2, "unread": 1})
    );
    assert_eq!(
        map["stranded_builds"]["coverage"],
        "urgent-and-emergency-backlog-builds"
    );

    let (status, map) = get(&app, "sales", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        map["stranded_builds"]["reading"],
        json!({"state": "withheld"})
    );
}

#[tokio::test]
async fn stranded_builds_require_gate_evidence_from_early_cars() {
    for (car_status, gate_status, gate_owner, expected) in [
        (JobStatus::Open, StepStatus::Pending, None, 1),
        (JobStatus::Closed, StepStatus::Skipped, None, 1),
        (
            JobStatus::Open,
            StepStatus::Ready,
            Some(Uuid::from_u128(1000)),
            1,
        ),
        (
            JobStatus::Open,
            StepStatus::Active,
            Some(Uuid::from_u128(1001)),
            0,
        ),
    ] {
        let (app, jobs) = app_with_intake();
        let item = Job {
            priority: Priority::Urgent,
            ..job(
                "backlog-item",
                &Uuid::from_u128(1).to_string(),
                "item",
                JobStatus::Open,
                json!({}),
            )
        };
        let run = job(
            "agent-run",
            &Uuid::from_u128(1001).to_string(),
            "run",
            JobStatus::Closed,
            json!({"packet": item.id.to_string(), "step": "build", "outcome": "refused"}),
        );
        let car = job(
            "ship-a-change",
            &Uuid::from_u128(3001).to_string(),
            "early car",
            car_status,
            json!({
                "agent_run": run.id.to_string(),
                "branch": "fix/early-car",
                "admitted_by": "boss dispatch --started",
                "outcome": (car_status == JobStatus::Closed).then_some("abandoned"),
            }),
        );
        for row in [&item, &run, &car] {
            jobs.create_job_at(row, t(NOW), &[]).await.unwrap();
        }
        let build = step(
            &item.id,
            "build",
            "Build",
            StepStatus::Active,
            json!({"agent_run": run.id.to_string()}),
        );
        let mut gate_metadata = json!({});
        if let Some(owner) = gate_owner {
            let gate_run = job(
                "gate-run",
                &Uuid::from_u128(2001).to_string(),
                "gate run",
                if gate_status == StepStatus::Active {
                    JobStatus::Open
                } else {
                    JobStatus::Closed
                },
                json!({"agent_run": owner}),
            );
            jobs.create_job_at(&gate_run, t(NOW), &[]).await.unwrap();
            gate_metadata = json!({"gate_run": gate_run.id, "build_run": run.id});
        }
        let gate = step(&car.id, "gate", "Gate", gate_status, gate_metadata);
        for row in [&build, &gate] {
            jobs.add_step_at(row, t(NOW), &[]).await.unwrap();
        }

        let (status, map) = get(&app, "operator", "/api/yard/regions").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            map["stranded_builds"]["reading"],
            json!({"state": "read", "count": expected, "unread": 0}),
            "car {car_status:?}, gate {gate_status:?}, gate owner {gate_owner:?}",
        );
    }
}

/// A CLAIM SAYS WHETHER ANYONE IS ON IT, END TO END (backlog 8e9d3723).
/// Two urgent items at `build` ACTIVE, both held by agent-claude: one
/// with an open agent-run building it, one whose run is gone — the shape
/// five urgent items sat in for days, printed identically. Through the
/// real router, with the agents registry wired, the first names its run
/// and the second says it has none; without the registry nobody can say
/// the holder is an agent, and the claim reads unread, never "no run".
#[tokio::test]
async fn an_agents_active_claim_names_its_open_run_or_says_it_has_none() {
    let agents: Arc<dyn boss_jobs::agents::AgentsRegistry> = Arc::new(
        boss_jobs::agents::InMemoryAgents::new()
            .with_agent("agent-claude", ["claude@algedonic.dev"]),
    );
    let door = Arc::new(boss_jobs::agent_budget::BudgetDoor {
        agents,
        runs: Arc::new(boss_jobs::agent_runs::InMemoryAgentRuns::new(vec![])),
    });
    let (app, jobs) = app_with_intake_and(Some(door));
    let (bare, bare_jobs) = app_with_intake();
    let claimed = |n: u128, title: &str| {
        let id = Uuid::from_u128(0xC1A1_0000_0000_0000_0000_0000_0000_0000 + n).to_string();
        Job {
            priority: Priority::Urgent,
            opened_at: Some(t("2026-09-18T09:00:00Z")),
            ..job("backlog-item", &id, title, JobStatus::Open, json!({}))
        }
    };
    let worked = claimed(1, "worked");
    let stalled = claimed(2, "stalled");
    let run = job(
        "agent-run",
        "c1a10000-0000-0000-0000-0000000000a1",
        "builder run: worked",
        JobStatus::Open,
        json!({ "packet": worked.id.to_string(), "step": "build" }),
    );
    for store in [&jobs, &bare_jobs] {
        for item in [&worked, &stalled] {
            store.create_job_at(item, t(NOW), &[]).await.unwrap();
            let mut build = step(&item.id, "build", "Build", StepStatus::Active, json!({}));
            build.assignee_id = Some("agent-claude".into());
            store.add_step_at(&build, t(NOW), &[]).await.unwrap();
        }
        store.create_job_at(&run, t(NOW), &[]).await.unwrap();
        let building = step(
            &run.id,
            "building",
            "Building",
            StepStatus::Active,
            json!({}),
        );
        store.add_step_at(&building, t(NOW), &[]).await.unwrap();
    }

    let (status, v) = get(&app, "operator", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let board = v["outranks"].as_array().expect("an answered board");
    let at = |title: &str| {
        board
            .iter()
            .find(|o| o["title"] == title)
            .unwrap_or_else(|| panic!("{title} on the board: {v}"))["at"]
            .clone()
    };
    assert_eq!(
        at("worked")["run"],
        json!({ "state": "building", "run": run.id.to_string() }),
        "{v}"
    );
    assert_eq!(at("stalled")["run"], json!({ "state": "no-run" }), "{v}");

    let (status, v) = get(&bare, "operator", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let board = v["outranks"].as_array().expect("an answered board");
    for o in board {
        assert_eq!(o["at"]["run"], json!({ "state": "unread" }), "{v}");
    }
}

/// The agents-registry-wired app, with one urgent item at `build`
/// ACTIVE held by agent-claude, and an open run building it owned by
/// `run_owner`. Answers the app, its store, and the run's id.
async fn a_claim_with_its_run(run_owner: &str) -> (axum::Router, Arc<InMemoryJobs>, String) {
    let agents: Arc<dyn boss_jobs::agents::AgentsRegistry> = Arc::new(
        boss_jobs::agents::InMemoryAgents::new()
            .with_agent("agent-claude", ["claude@algedonic.dev"]),
    );
    let door = Arc::new(boss_jobs::agent_budget::BudgetDoor {
        agents,
        runs: Arc::new(boss_jobs::agent_runs::InMemoryAgentRuns::new(vec![])),
    });
    let (app, jobs) = app_with_intake_and(Some(door));
    let item = Job {
        priority: Priority::Urgent,
        opened_at: Some(t("2026-09-18T09:00:00Z")),
        ..job(
            "backlog-item",
            "c1a20000-0000-0000-0000-000000000001",
            "worked",
            JobStatus::Open,
            json!({}),
        )
    };
    jobs.create_job_at(&item, t(NOW), &[]).await.unwrap();
    let mut build = step(&item.id, "build", "Build", StepStatus::Active, json!({}));
    build.assignee_id = Some("agent-claude".into());
    jobs.add_step_at(&build, t(NOW), &[]).await.unwrap();
    let run = Job {
        owner_id: run_owner.to_string(),
        ..job(
            "agent-run",
            "c1a20000-0000-0000-0000-0000000000a1",
            "builder run: worked",
            JobStatus::Open,
            json!({ "packet": item.id.to_string(), "step": "build" }),
        )
    };
    jobs.create_job_at(&run, t(NOW), &[]).await.unwrap();
    let building = step(
        &run.id,
        "building",
        "Building",
        StepStatus::Active,
        json!({}),
    );
    jobs.add_step_at(&building, t(NOW), &[]).await.unwrap();
    (app, jobs, run.id.to_string())
}

/// The run the board read for the one claimed item, as `role` reads it.
async fn claimed_run(app: &axum::Router, role: &str) -> Value {
    let (status, v) = get(app, role, "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let board = v["outranks"].as_array().expect("an answered board");
    assert_eq!(board.len(), 1, "the claimed item is on {role}'s board: {v}");
    board[0]["at"]["run"].clone()
}

/// A NARROWED CALLER IS NEVER TOLD A CLAIM HAS NO RUN (backlog 57326714,
/// review c58e1892 F2). A caller who reads only its own packets sees the
/// item it owns and not the run another actor owns, so judging the runs
/// it was handed would say `no-run` — a confident wrong "stalled". The
/// board judges runs only for a caller who reads every packet
/// (`reads_every_packet` in `MapRows::outranks`), and this holds it:
/// with that guard gone, the narrowed answer is `no-run`. The control is
/// the operator on the same store, who reads the run building it.
#[tokio::test]
async fn a_narrowed_caller_reads_a_claims_run_as_unread_never_as_no_run() {
    let (app, _jobs, run) = a_claim_with_its_run("agent-claude").await;
    assert_eq!(
        claimed_run(&app, "operator").await,
        json!({ "state": "building", "run": run })
    );
    assert_eq!(
        claimed_run(&app, "sales").await,
        json!({ "state": "unread" })
    );
}

/// THE CLOSED RUNS CANNOT CUT THE OPEN ONES (backlog e2519eca item 4).
/// The board judges only the OPEN runs, but they were read on one page
/// of `TAIL_WINDOW` (400) beside every run that closed within reach, so
/// a busy two days of finished runs cut the page and every claim on the
/// board read `unread` — measured 2026-10-10 05:10Z at 9 open and 288
/// closed within reach, 297 of the 400. The open runs are their own
/// read now: 400 closed runs beside the one building the item leave the
/// claim judged. Before, the page held 400 of 401 and the claim read
/// unread.
#[tokio::test]
async fn closed_runs_within_reach_do_not_cut_a_claims_open_run() {
    let (app, jobs, run) = a_claim_with_its_run("emp-david").await;
    for n in 0..400u128 {
        let closed = job(
            "agent-run",
            &Uuid::from_u128(0xC1A4_0000_0000_0000_0000_0000_0000_0000 + n).to_string(),
            "a finished run",
            JobStatus::Closed,
            json!({}),
        );
        jobs.create_job_at(&closed, t(NOW), &[]).await.unwrap();
    }
    assert_eq!(
        claimed_run(&app, "operator").await,
        json!({ "state": "building", "run": run })
    );
}

/// A CUT PAGE OF OPEN RUNS IS NEVER JUDGED (backlog 57326714, review
/// c58e1892 F2). The open runs are read one page of the API's
/// `MAX_LIMIT` (1000) deep; past it, the run working a claim may be the
/// one the page left out, and judging the page would say `no-run`. The
/// board judges runs only when the page held every open run
/// (`agent_runs_whole`), and this holds it: 1000 other open runs beside
/// the one building the item make the page cut, and the claim reads
/// unread. With that guard gone the answer is a judged run — building
/// or no-run, whichever side of the cut the run landed — never unread.
#[tokio::test]
async fn a_cut_page_of_runs_reads_a_claims_run_as_unread() {
    let (app, jobs, _run) = a_claim_with_its_run("emp-david").await;
    for n in 0..1000u128 {
        let other = job(
            "agent-run",
            &Uuid::from_u128(0xC1A3_0000_0000_0000_0000_0000_0000_0000 + n).to_string(),
            "another run",
            JobStatus::Open,
            json!({}),
        );
        jobs.create_job_at(&other, t(NOW), &[]).await.unwrap();
    }
    assert_eq!(
        claimed_run(&app, "operator").await,
        json!({ "state": "unread" })
    );
    let (status, map) = get(&app, "operator", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        map["stranded_builds"]["reading"],
        json!({"state": "open-runs-capped"})
    );
}

/// A REVIEWER THAT CLOSED WITHIN REACH IS DELIVERED TOO (backlog
/// 06a6a11a; review run 4286c5d0, CHANGES at 182ebc74, finding 1). The
/// top board reads the open runs PLUS every run closed within reach, and
/// hands both to the claim judge as the runs it carries; the by-id read
/// of the runs a claim names skipped every carried id, closed ones
/// included, and the verdict was looked up only among the by-id rows. So
/// a reviewer that recorded CHANGES at the car's head and closed TODAY
/// read `no-run`, printed `STALLED: claimed, no open run`, for the whole
/// reach window — exactly when the board is read — and `delivered` only
/// once it aged out. Two held cars differ only in when their reviewer
/// closed: outside reach (by-id) and inside it (carried). Both read the
/// same delivered verdict, in every section or in none.
#[tokio::test]
async fn a_reviewer_closed_within_reach_reads_delivered_like_one_closed_before_it() {
    const H1: &str = "1152416e7552a88f91f19279218c052514873dcc";
    let agents: Arc<dyn boss_jobs::agents::AgentsRegistry> = Arc::new(
        boss_jobs::agents::InMemoryAgents::new()
            .with_agent("agent-claude", ["claude@algedonic.dev"]),
    );
    let door = Arc::new(boss_jobs::agent_budget::BudgetDoor {
        agents,
        runs: Arc::new(boss_jobs::agent_runs::InMemoryAgentRuns::new(vec![])),
    });
    let (app, jobs) = app_with_intake_and(Some(door));
    let mut expected = Vec::new();
    for (n, title, closed_on) in [
        (1u128, "closed before reach", (2026, 1, 2)),
        (2u128, "closed within reach", (2026, 9, 19)),
    ] {
        let car = Job {
            priority: Priority::Urgent,
            opened_at: Some(t("2026-09-18T09:00:00Z")),
            ..job(
                "ship-a-change",
                &Uuid::from_u128(0xC1A3_0000_0000_0000_0000_0000_0000_0000 + n).to_string(),
                title,
                JobStatus::Open,
                json!({}),
            )
        };
        let run = Job {
            closed_on: NaiveDate::from_ymd_opt(closed_on.0, closed_on.1, closed_on.2),
            ..job(
                "agent-run",
                &Uuid::from_u128(0xC1A3_0000_0000_0000_0000_0000_0000_00A0 + n).to_string(),
                "reviewer run",
                JobStatus::Closed,
                json!({ "packet": car.id.to_string(), "step": "review",
                        "review": { "car": car.id.to_string(), "verdict": "changes",
                                    "reviewed_sha": H1 } }),
            )
        };
        jobs.create_job_at(&car, t(NOW), &[]).await.unwrap();
        let mut review = step(
            &car.id,
            "review",
            "Open for review",
            StepStatus::Active,
            json!({ "hold": "trust boundary", "hold_sha": H1,
                    "agent_run": run.id.to_string() }),
        );
        review.assignee_id = Some("agent-claude".into());
        jobs.add_step_at(&review, t(NOW), &[]).await.unwrap();
        jobs.create_job_at(&run, t(NOW), &[]).await.unwrap();
        expected.push((
            title,
            json!({ "state": "delivered", "run": run.id.to_string(),
                    "verdict": "changes", "head": H1 }),
        ));
    }

    let (status, v) = get(&app, "operator", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let board = v["outranks"].as_array().expect("an answered board");
    for (title, run) in expected {
        let on = board
            .iter()
            .find(|o| o["title"] == title)
            .unwrap_or_else(|| panic!("{title} on the board: {v}"));
        assert_eq!(on["at"]["run"], run, "{title}: {v}");
    }
}

/// A READY STEP NOTHING CAN DISPATCH, END TO END (backlog e2519eca).
/// ff309ce6's shape: backlog-item's `prove-delivery` READY, held by
/// agent-claude, declaring no agent block — `boss dispatch` refuses it
/// and no person holds it. Through the real router: that step names its
/// row; the same step held by a person does not; and a ready `build`
/// whose packet carries no block of its own resolves the ACTIVE row's,
/// as the station queue and the claim door do, so it is dispatchable.
#[tokio::test]
async fn a_ready_step_nothing_can_dispatch_names_its_row() {
    let agents: Arc<dyn boss_jobs::agents::AgentsRegistry> = Arc::new(
        boss_jobs::agents::InMemoryAgents::new()
            .with_agent("agent-claude", ["claude@algedonic.dev"]),
    );
    let door = Arc::new(boss_jobs::agent_budget::BudgetDoor {
        agents,
        runs: Arc::new(boss_jobs::agent_runs::InMemoryAgentRuns::new(vec![])),
    });
    let (app, jobs) = app_with_intake_and(Some(door));
    let build_fields = boss_jobs::registry::seedable_platform_workflows()
        .into_iter()
        .find(|s| s.kind == "backlog-item")
        .and_then(|s| s.steps.into_iter().find(|st| st.title == "build"))
        .expect("backlog-item declares build")
        .fields;
    let item = |n: u128, title: &str| {
        let id = Uuid::from_u128(0xD15C_0000_0000_0000_0000_0000_0000_0000 + n).to_string();
        Job {
            priority: Priority::Urgent,
            opened_at: Some(t("2026-09-18T09:00:00Z")),
            ..job("backlog-item", &id, title, JobStatus::Open, json!({}))
        }
    };
    for (n, title, slug, who) in [
        (1, "unfunded", "prove-delivery", "agent-claude"),
        (2, "a person's", "prove-delivery", "emp-david"),
        (3, "funded by the row", "build", "agent-claude"),
    ] {
        let packet = item(n, title);
        jobs.create_job_at(&packet, t(NOW), &[]).await.unwrap();
        let mut s = step(&packet.id, slug, slug, StepStatus::Ready, json!({}));
        s.assignee_id = Some(who.into());
        if slug == "build" {
            s.fields = build_fields.clone();
        }
        jobs.add_step_at(&s, t(NOW), &[]).await.unwrap();
    }

    let (status, v) = get(&app, "operator", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let board = v["outranks"].as_array().expect("an answered board");
    let dispatch = |title: &str| {
        board
            .iter()
            .find(|o| o["title"] == title)
            .unwrap_or_else(|| panic!("{title} on the board: {v}"))["at"]["dispatch"]
            .clone()
    };
    assert_eq!(
        dispatch("unfunded"),
        json!({ "state": "undispatchable", "kind": "backlog-item", "version": 16 }),
        "{v}"
    );
    assert_eq!(dispatch("a person's"), Value::Null, "{v}");
    assert_eq!(dispatch("funded by the row"), Value::Null, "{v}");
}

/// THE HOST THAT ANSWERED NOTHING IS STILL DRAWN (backlog 49ed87b4).
/// The runners used to be named only by the ops-requests they happened
/// to have answered, so a host that died was drawn nowhere — and an
/// absent glyph is indistinguishable from a runner that does not exist.
/// This pins the read that closes it: the handler asks the ESTATE
/// REGISTRY which hosts should have a runner, and each declared host
/// stands in the PLANT — the strip of machinery that serves every region
/// (design 62de32ae, decision 11) — whether or not it has said anything.
#[tokio::test]
async fn a_declared_runner_host_stands_on_the_map_with_no_request_of_its_own() {
    let (app, jobs) = app();
    seed(&jobs).await;
    let node = |id: &str, roles: &[&str]| boss_jobs::port::EstateNodeInput {
        id: id.to_string(),
        label: id.to_string(),
        address: "10.20.0.15".to_string(),
        role: "forge".to_string(),
        roles: roles.iter().map(|r| r.to_string()).collect(),
        cpu: None,
        memory_gb: None,
        disk_gb: None,
        notes: None,
        disks: None,
    };
    let stamp = boss_core::publisher::EventStamp::new(
        "jobs",
        boss_core::actor::ActorId::Automation("estate-seed".into()),
    );
    jobs.declare_estate_nodes(
        &[
            node("forge", &[boss_jobs::regions::OPS_RUNNER_ROLE]),
            node("w-1", &[]),
        ],
        &stamp,
    )
    .await
    .expect("the declaration lands");

    let (status, v) = get(&app, "operator", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let machines = v["plant"].as_array().unwrap();
    let ids: Vec<&str> = machines.iter().map(|m| m["id"].as_str().unwrap()).collect();
    assert_eq!(
        ids,
        vec!["runner:host:forge"],
        "the declared host is drawn; a node that declares no runner is not invented"
    );
    assert_eq!(machines[0]["state"], "unknown");
    assert!(
        machines[0]["why"]
            .as_str()
            .unwrap()
            .contains("declares an ops-runner"),
        "{}",
        machines[0]["why"]
    );
}

/// A NARROWED SCOPE IS NOT HANDED THE ESTATE (backlog 0f462796 item 1,
/// built on the car of 070de88c). The estate registry is not scoped by
/// packet: it names every host and what it runs. The map asked policy
/// for its packet rows and then read the registry for any caller whose
/// scope was not empty, so a caller who may read only its OWN packets
/// was drawn each ops-runner host by id and label. The rule the moves
/// reading keeps is the rule here: below a full packet scope, a read
/// that is not scoped by packet is not made. The control is the
/// operator, whose full scope still draws the host from the same
/// registry — so the absence below is the gate, not an empty estate.
#[tokio::test]
async fn a_narrowed_scope_is_not_drawn_the_estates_runner_hosts() {
    let (app, jobs) = app();
    seed(&jobs).await;
    let stamp = boss_core::publisher::EventStamp::new(
        "jobs",
        boss_core::actor::ActorId::Automation("estate-seed".into()),
    );
    jobs.declare_estate_nodes(
        &[boss_jobs::port::EstateNodeInput {
            id: "forge".to_string(),
            label: "the forge".to_string(),
            address: "10.20.0.15".to_string(),
            role: "forge".to_string(),
            roles: vec![boss_jobs::regions::OPS_RUNNER_ROLE.to_string()],
            cpu: None,
            memory_gb: None,
            disk_gb: None,
            notes: None,
            disks: None,
        }],
        &stamp,
    )
    .await
    .expect("the declaration lands");

    let (status, narrowed) = get(&app, "sales", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK, "{narrowed}");
    let text = narrowed.to_string();
    assert!(
        !text.contains("runner:host:forge") && !text.contains("the forge"),
        "a caller who reads only its own packets was drawn the estate's runner host: {}",
        narrowed["plant"]
    );

    let (_, operator) = get(&app, "operator", "/api/yard/regions").await;
    let ids: Vec<&str> = operator["plant"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert!(
        ids.contains(&"runner:host:forge"),
        "the control: a full scope still draws the declared host: {ids:?}"
    );
}

/// A FULL PACKET SCOPE IS NOT A READ ON THE ESTATE (backlog 0964ba80).
/// `/api/estate/nodes` answers only a caller policy grants Read on
/// `estate` at scope all (`estate_read_refusal`); the map drew the same
/// registry's hosts for any caller who read every packet, without
/// asking. Now it asks the registry door's own question first, and a
/// caller it refuses is drawn no host — the empty list a narrowed scope
/// gets, never "the estate could not be read", which would be a
/// failure's words for a refusal. The control is the operator, granted
/// both, who is still drawn the host.
#[tokio::test]
async fn a_full_packet_scope_without_read_on_the_estate_is_not_drawn_its_hosts() {
    let (app, jobs) = app();
    seed(&jobs).await;
    let stamp = boss_core::publisher::EventStamp::new(
        "jobs",
        boss_core::actor::ActorId::Automation("estate-seed".into()),
    );
    jobs.declare_estate_nodes(
        &[boss_jobs::port::EstateNodeInput {
            id: "forge".to_string(),
            label: "the forge".to_string(),
            address: "10.20.0.15".to_string(),
            role: "forge".to_string(),
            roles: vec![boss_jobs::regions::OPS_RUNNER_ROLE.to_string()],
            cpu: None,
            memory_gb: None,
            disk_gb: None,
            notes: None,
            disks: None,
        }],
        &stamp,
    )
    .await
    .expect("the declaration lands");

    // The estate door itself refuses this caller — the question the map
    // must ask is the one this answers.
    let (status, _) = get(&app, "packets-only", "/api/estate/nodes").await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, v) = get(&app, "packets-only", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let text = v.to_string();
    assert!(
        !text.contains("runner:host:forge") && !text.contains("the forge"),
        "a caller the estate door refuses was drawn its runner host: {}",
        v["plant"]
    );
    assert!(
        !text.contains("estate registry could not be read"),
        "a refusal in a failure's words: {}",
        v["plant"]
    );

    let (_, operator) = get(&app, "operator", "/api/yard/regions").await;
    let ids: Vec<&str> = operator["plant"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert!(
        ids.contains(&"runner:host:forge"),
        "the control: Read on the estate still draws the declared host: {ids:?}"
    );
}
