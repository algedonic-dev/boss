//! A station frame returns when its terminal completes (backlog 074cb7c8,
//! design ac03ddee D4): the pop, the skip of the frame's other open steps
//! and the return contract's judgement land in one transaction, and the
//! log they leave rebuilds the same stack.
//!
//! Before this, a frame was pushed and never popped: a frame's terminal
//! completed, its alternative terminal stayed pending, nothing recorded
//! the return, and the return planner (`plan_frame_return`, dbcc0fed) had
//! no caller. Every test here drives Postgres, and one drives the real
//! step door.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use boss_core::actor::ActorId;
use boss_core::event::Event;
use boss_core::job::{
    Job, JobId, JobStatus, Priority, Step, StepField, StepId, StepStatus, Subject,
};
use boss_core::port::EventBus;
use boss_core::publisher::{DomainPublisher, EventStamp};
use boss_jobs::events::{JOB_UPDATED, STATION_FRAME_POPPED, STATION_FRAME_PUSHED, STEP_UPDATED};
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::registry::{PgWorkflows, StepSpec, Terminal, WorkflowRegistry, WorkflowSpec};
use boss_jobs::station_frames::{FramePopped, FramePushed, replay};
use boss_jobs::station_queue::StationPredicate;
use boss_jobs::station_routes::{StationRoute, StationRouteSet};
use boss_jobs::stations::{StationMode, StationTrustBoundary};
use boss_jobs::step_registry::StepRegistry;
use boss_jobs::{JobsRepository, PgJobs, PgStations, StationKind, StationRegistry, StationSpec};
use boss_policy_client::{
    AccessTier, Action, FakePolicyClient, PolicyClient, Resource, Scope, User,
};
use boss_testing::{RecordingEventBus, TestDb};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const STATION: &str = "frame-return-stable-id";
const ROUTING_PARENT: &str = "frame-return-parent";
const ROUTING_TARGET: &str = "routed-sibling";
const TARGET_WORKFLOW: &str = "routed-sibling-intake";

/// The station's protocol: inspect, then one of two terminals. `done`
/// requires `required` on the packet when it is given.
fn workflow(required: Option<&str>) -> WorkflowSpec {
    let mut spec = WorkflowSpec::platform_seed(
        "frame-return-intake",
        "Frame return intake",
        "test",
        vec!["custom".into()],
        vec![
            StepSpec {
                title: "inspect".into(),
                kind: "task".into(),
                ready_when: "true".into(),
                ..Default::default()
            },
            StepSpec {
                title: "finish".into(),
                kind: "task".into(),
                ready_when: "steps.inspect.done".into(),
                terminal: Some(Terminal {
                    outcome: "done".into(),
                }),
                ..Default::default()
            },
            StepSpec {
                title: "refuse".into(),
                kind: "task".into(),
                ready_when: "steps.inspect.done".into(),
                terminal: Some(Terminal {
                    outcome: "refused".into(),
                }),
                ..Default::default()
            },
        ],
    );
    let done_fields: Vec<&str> = required.into_iter().collect();
    spec.metadata = json!({
        "owner": STATION,
        "returns": {
            "version": 1,
            "outcomes": [
                {"outcome": "done", "required_fields": done_fields},
                {"outcome": "refused"}
            ]
        }
    });
    spec
}

fn stamp() -> EventStamp {
    EventStamp::new("jobs", ActorId::Human("emp-cto".into()))
}

/// The station and its protocol, published.
async fn station(db: &TestDb, required: Option<&str>) {
    station_with(db, workflow(required)).await;
}

/// The station, admitting with `protocol` published through the
/// reconcile door, which runs the publish lint.
async fn station_with(db: &TestDb, protocol: WorkflowSpec) {
    station_with_parent(db, protocol, None).await;
}

async fn station_with_parent(db: &TestDb, protocol: WorkflowSpec, parent: Option<&str>) {
    let stamp = stamp();
    let kind = protocol.kind.clone();
    PgWorkflows::for_fixture(db.pool.clone())
        .bootstrap_reconcile(&[protocol], stamp.actor(), stamp.timestamp)
        .await
        .unwrap();
    let stations = PgStations::new(db.pool.clone());
    let spec = StationSpec {
        id: Some(STATION.into()),
        parent: parent.map(str::to_owned),
        admits_with: Some(kind),
        mode: Some(StationMode::Standing),
        ..StationSpec::draft(
            "frame-return-display-name",
            "Frame return station",
            StationKind::Group,
            StationPredicate {
                kind: Some("ship-a-change".into()),
                ..Default::default()
            },
            stamp.timestamp,
        )
    };
    stations
        .create_draft(spec.clone(), stamp.actor(), stamp.timestamp)
        .await
        .unwrap();
    stations
        .publish(&spec.name, stamp.actor(), stamp.timestamp)
        .await
        .unwrap();
}

async fn routing_fixture(db: &TestDb) -> (StationRouteSet, Uuid) {
    let stations = PgStations::new(db.pool.clone());
    let stamp = stamp();
    let protocol = workflow(None);
    let mut parent_protocol = protocol.clone();
    parent_protocol.kind = "frame-return-parent-intake".into();
    parent_protocol.metadata["owner"] = json!(ROUTING_PARENT);
    let mut target_protocol = protocol.clone();
    target_protocol.kind = TARGET_WORKFLOW.into();
    target_protocol.metadata["owner"] = json!(ROUTING_TARGET);
    let workflows = PgWorkflows::for_fixture(db.pool.clone());
    workflows
        .bootstrap_reconcile(
            &[parent_protocol.clone(), target_protocol.clone()],
            stamp.actor(),
            stamp.timestamp,
        )
        .await
        .unwrap();
    target_protocol.label = "Routed sibling intake".into();
    workflows
        .bootstrap_reconcile(&[target_protocol.clone()], stamp.actor(), stamp.timestamp)
        .await
        .unwrap();
    for (name, parent) in [
        (ROUTING_PARENT, None),
        (ROUTING_TARGET, Some(ROUTING_PARENT)),
    ] {
        let mut row = StationSpec::draft(
            name,
            name,
            StationKind::Group,
            StationPredicate::default(),
            stamp.timestamp,
        );
        row.status = boss_jobs::registry::WorkflowStatus::Active;
        row.id = Some(name.into());
        row.parent = parent.map(str::to_owned);
        row.mode = Some(StationMode::Standing);
        row.admits_with = Some(if parent.is_none() {
            parent_protocol.kind.clone()
        } else {
            target_protocol.kind.clone()
        });
        stations
            .publish_declared(row, stamp.actor(), stamp.timestamp)
            .await
            .unwrap();
    }
    station_with_parent(db, protocol, Some(ROUTING_PARENT)).await;
    let draft = StationRouteSet {
        parent: ROUTING_PARENT.into(),
        version: 1,
        rules: [
            (STATION, "done", ROUTING_TARGET),
            (STATION, "refused", ROUTING_TARGET),
            (ROUTING_TARGET, "done", STATION),
            (ROUTING_TARGET, "refused", STATION),
        ]
        .into_iter()
        .map(|(from, outcome, to)| StationRoute {
            from: from.into(),
            outcome: outcome.into(),
            to: to.into(),
        })
        .collect(),
    };
    let staged = stations.stage_routing_draft(&draft, &stamp).await.unwrap();
    let published = stations
        .publish_routing(ROUTING_PARENT, draft.version, staged, &stamp)
        .await
        .unwrap();
    (draft, published)
}

async fn nested_terminal(repo: &PgJobs) -> (JobId, FramePushed) {
    let (job, _) = packet(repo).await;
    repo.admit_station_frame_at(&job, ROUTING_PARENT, Uuid::new_v4(), &stamp())
        .await
        .unwrap()
        .unwrap();
    let (_, child) = admit(repo, job).await;
    complete_row(repo, child.step_ids[0]).await;
    complete_row(repo, child.step_ids[2]).await;
    (job, child)
}

#[tokio::test(flavor = "multi_thread")]
async fn nested_return_admits_the_routed_child_pinned_and_only_once() {
    let db = TestDb::new().await;
    let (mut draft, published) = routing_fixture(&db).await;
    let repo = PgJobs::new(db.pool.clone());
    let (job, child) = nested_terminal(&repo).await;
    let terminal = child.step_ids[2];
    let stamp = stamp();
    let receipt = repo
        .return_station_frame_at(&job, terminal, &stamp)
        .await
        .unwrap()
        .unwrap();
    let recorded = ledger(&db, job).await;
    let (_, _, pop_kind, pop) = &recorded[recorded.len() - 2];
    let (_, _, push_kind, pushed) = recorded.last().unwrap();
    assert_eq!(pop_kind, STATION_FRAME_POPPED);
    assert_eq!(push_kind, STATION_FRAME_PUSHED);
    assert_eq!(pop["outcome"], "refused");
    assert_eq!(
        pop["parent_route"],
        json!({"parent": ROUTING_PARENT, "publication": published, "version": 1,
            "destination": {"kind": "child", "station": ROUTING_TARGET}})
    );
    let frames = rebuilt(&db, job).await;
    let [parent, source, target] = frames.as_slice() else {
        panic!("expected parent, returned source and routed target: {frames:?}");
    };
    assert!(parent.returned.is_none());
    assert_eq!(source.returned.as_ref().unwrap().returned, receipt);
    assert!(target.returned.is_none());
    assert_eq!(target.admitted.station, ROUTING_TARGET);
    assert_eq!(target.admitted.workflow_kind, TARGET_WORKFLOW);
    assert_eq!(target.admitted.workflow_version, 2);
    assert_eq!(pushed["step_ids"], json!(target.admitted.step_ids));
    assert_eq!(
        step(&repo, target.admitted.step_ids[0]).await.status,
        StepStatus::Ready
    );

    draft.version = 2;
    draft.rules[1].to = STATION.into();
    let stations = PgStations::new(db.pool.clone());
    let staged = stations.stage_routing_draft(&draft, &stamp).await.unwrap();
    stations
        .publish_routing(ROUTING_PARENT, draft.version, staged, &stamp)
        .await
        .unwrap();
    assert_eq!(
        repo.return_station_frame_at(&job, terminal, &stamp)
            .await
            .unwrap(),
        Some(receipt.clone())
    );
    assert_eq!(ledger(&db, job).await, recorded);
    assert_eq!(rebuilt(&db, job).await, frames);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unmatched_pinned_outcome_names_the_parent_wait_once() {
    let db = TestDb::new().await;
    let (mut draft, _) = routing_fixture(&db).await;
    let repo = PgJobs::new(db.pool.clone());
    let (job, child) = nested_terminal(&repo).await;
    let terminal = child.step_ids[2];

    // The old frame can still return `refused`. The replacement station
    // protocol and current routing rules no longer declare that outcome.
    let stamp = stamp();
    let mut replacement = workflow(None);
    replacement.kind = "frame-return-replacement".into();
    replacement.steps.pop().unwrap();
    replacement.metadata["returns"]["outcomes"] = json!([{"outcome": "done"}]);
    PgWorkflows::for_fixture(db.pool.clone())
        .bootstrap_reconcile(&[replacement.clone()], stamp.actor(), stamp.timestamp)
        .await
        .unwrap();
    let stations = PgStations::new(db.pool.clone());
    let mut source = stations
        .get_active("frame-return-display-name")
        .await
        .unwrap();
    source.version += 1;
    source.admits_with = Some(replacement.kind);
    stations
        .publish_declared(source, stamp.actor(), stamp.timestamp)
        .await
        .unwrap();
    draft.version += 1;
    draft
        .rules
        .retain(|rule| rule.from != STATION || rule.outcome != "refused");
    let staged = stations.stage_routing_draft(&draft, &stamp).await.unwrap();
    let published = stations
        .publish_routing(ROUTING_PARENT, draft.version, staged, &stamp)
        .await
        .unwrap();

    let receipt = repo
        .return_station_frame_at(&job, terminal, &stamp)
        .await
        .unwrap()
        .unwrap();
    let frames = rebuilt(&db, job).await;
    let [parent, returned] = frames.as_slice() else {
        panic!("an unmatched outcome must leave the parent without a new child: {frames:?}");
    };
    assert!(parent.returned.is_none());
    let pop = returned.returned.as_ref().unwrap();
    assert_eq!(pop.returned, receipt);
    assert_eq!(
        json!(receipt.parent_route),
        json!({"parent": ROUTING_PARENT, "publication": published, "version": 2,
            "destination": {"kind": "unrouted"}})
    );
    let read = served_steps(&app(&db), job).await;
    let terminal_row = read
        .iter()
        .find(|step| step["id"] == json!(terminal.to_string()))
        .unwrap();
    assert_eq!(
        terminal_row["metadata"]["held_for_parent_route"],
        json!({"station": ROUTING_PARENT, "child": STATION, "outcome": "refused",
            "pop_event": pop.event_id, "publication": published, "version": 2,
            "since": stamp.timestamp.to_rfc3339()})
    );
    let recorded = ledger(&db, job).await;
    assert_eq!(
        repo.return_station_frame_at(&job, terminal, &stamp)
            .await
            .unwrap(),
        Some(receipt)
    );
    assert_eq!(ledger(&db, job).await, recorded);
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_routed_push_rolls_back_the_pop_skips_and_new_steps() {
    let db = TestDb::new().await;
    routing_fixture(&db).await;
    let repo = PgJobs::new(db.pool.clone());
    let (job, child) = nested_terminal(&repo).await;
    let before = ledger(&db, job).await;
    let step_count = repo.list_steps(&job).await.unwrap().len();
    sqlx::query(
        "ALTER TABLE event_outbox ADD CONSTRAINT refuse_routed_push
         CHECK (kind <> 'jobs.job.station_frame_pushed' OR payload->>'station' <> 'routed-sibling')",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let result = repo
        .return_station_frame_at(&job, child.step_ids[2], &stamp())
        .await;
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("refuse_routed_push")
    );
    assert_eq!(ledger(&db, job).await, before);
    assert_eq!(repo.list_steps(&job).await.unwrap().len(), step_count);
    assert_eq!(
        step(&repo, child.step_ids[1]).await.status,
        StepStatus::Pending
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_trust_boundary_blocks_a_previously_ordinary_route() {
    let db = TestDb::new().await;
    routing_fixture(&db).await;
    let repo = PgJobs::new(db.pool.clone());
    let (job, child) = nested_terminal(&repo).await;
    let before = ledger(&db, job).await;
    let stations = PgStations::new(db.pool.clone());
    let mut target = stations.get_active(ROUTING_TARGET).await.unwrap();
    target.version += 1;
    target.trust_boundary = Some(StationTrustBoundary::Policy);
    let stamp = stamp();
    stations
        .publish_declared(target, stamp.actor(), stamp.timestamp)
        .await
        .unwrap();

    let result = repo
        .return_station_frame_at(&job, child.step_ids[2], &stamp)
        .await;
    assert!(result.unwrap_err().to_string().contains("trust boundary"));
    assert_eq!(ledger(&db, job).await, before);
}

/// The ops-request David's passkey approved for releasing `parent`'s held
/// draft `version` (event `draft_event`), as the ceremony leaves it.
async fn davids_release(db: &TestDb, parent: &str, version: i32, draft_event: Uuid) -> Uuid {
    use boss_jobs::station_route_release::{RELEASE_VERB, release_args};

    let title = "Approve the plan: release-held-parent-routing on forge";
    let metadata = json!({
        "plan": "release a held parent route set\n",
        "verb": RELEASE_VERB,
        "host": "forge",
        "args": release_args(parent, version, draft_event),
        "rendered_plan_sha256": "0".repeat(64),
        "decision": "approved",
    });
    let shape = boss_core::job::step_shape_hash(title, &metadata);
    let job = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO jobs (id, kind, subject_kind, subject_id, title, owner_id, status, priority, \
         opened_on, closed_on) VALUES ($1, 'ops-request', 'custom', $2, 'Release held routes', \
         'emp-david', 'closed', 'standard', CURRENT_DATE, CURRENT_DATE)",
    )
    .bind(job)
    .bind(parent)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO steps (id, job_id, kind, title, status, spec_slug, assurance_required, \
         sign_offs_required, sign_offs, metadata) VALUES ($1, $2, 'sign-off', $3, 'completed', \
         'approve', 'presence', '[\"platform-admin\"]'::jsonb, $4, $5)",
    )
    .bind(Uuid::new_v4())
    .bind(job)
    .bind(title)
    .bind(json!([{
        "authority_id": "emp-david",
        "role": "platform-admin",
        "stamped_at": "2026-12-13T12:00:00Z",
        "shape_hash": shape,
        "assurance": "presence",
        "presence_nonce": "nonce-1",
    }]))
    .bind(metadata)
    .execute(&db.pool)
    .await
    .unwrap();
    job
}

/// D9(d) of design ac03ddee (aae79d4d): a route into a trust-boundary
/// station admits once David's passkey release made its publication live,
/// under the mark he released. A mark changed after his release is a
/// judgement he did not make, and the next pop into it stays held.
#[tokio::test(flavor = "multi_thread")]
async fn a_released_route_admits_into_its_protected_destination() {
    use boss_jobs::station_route_release::RoutingRelease;

    let db = TestDb::new().await;
    let (mut draft, _) = routing_fixture(&db).await;
    let repo = PgJobs::new(db.pool.clone());
    let stations = PgStations::new(db.pool.clone());
    let stamp = stamp();
    let mark = |boundary| {
        let stations = &stations;
        let stamp = &stamp;
        async move {
            let mut target = stations.get_active(ROUTING_TARGET).await.unwrap();
            target.version += 1;
            target.trust_boundary = Some(boundary);
            stations
                .publish_declared(target, stamp.actor(), stamp.timestamp)
                .await
                .unwrap();
        }
    };
    mark(StationTrustBoundary::Policy).await;
    draft.version = 2;
    let staged = stations.stage_routing_draft(&draft, &stamp).await.unwrap();
    stations
        .hold_routing_publication(ROUTING_PARENT, 2, staged, &stamp)
        .await
        .unwrap();
    let approval = davids_release(&db, ROUTING_PARENT, 2, staged).await;
    let released = stations
        .release_routing_publication(
            ROUTING_PARENT,
            2,
            staged,
            approval,
            &["emp-david".to_string()],
            &stamp,
        )
        .await
        .unwrap();
    let RoutingRelease::Live { event_id, .. } = released else {
        panic!("David's release did not go live: {released:?}");
    };

    let (job, child) = nested_terminal(&repo).await;
    repo.return_station_frame_at(&job, child.step_ids[2], &stamp)
        .await
        .unwrap()
        .unwrap();
    let recorded = ledger(&db, job).await;
    let (_, _, pop_kind, pop) = &recorded[recorded.len() - 2];
    assert_eq!(pop_kind, STATION_FRAME_POPPED);
    assert_eq!(pop["parent_route"]["publication"], json!(event_id));
    let frames = rebuilt(&db, job).await;
    assert_eq!(frames.last().unwrap().admitted.station, ROUTING_TARGET);
    assert!(frames.last().unwrap().returned.is_none());

    mark(StationTrustBoundary::Money).await;
    let (job, child) = nested_terminal(&repo).await;
    let before = ledger(&db, job).await;
    let refused = repo
        .return_station_frame_at(&job, child.step_ids[2], &stamp)
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("held for David"), "{refused}");
    assert_eq!(ledger(&db, job).await, before);
}

/// An open packet with one completed step of its own, at sort order 7.
async fn packet(repo: &PgJobs) -> (JobId, StepId) {
    let mut job = Job::new(
        "ship-a-change",
        Subject::new("custom", "frame-return"),
        "Frame return",
        "emp-test",
        Priority::Standard,
        Utc::now().date_naive(),
    );
    job.status = JobStatus::Open;
    repo.create_job(&job).await.unwrap();
    let mut own = Step::new(job.id, "task", "Inspect parent", 7);
    own.spec_slug = Some("inspect".into());
    own.status = StepStatus::Completed;
    repo.add_step(&own).await.unwrap();
    (job.id, own.id)
}

async fn admit(repo: &PgJobs, job: JobId) -> (Uuid, FramePushed) {
    let push = Uuid::new_v4();
    let frame = repo
        .admit_station_frame_at(&job, STATION, push, &stamp())
        .await
        .unwrap()
        .unwrap();
    (push, frame)
}

async fn step(repo: &PgJobs, id: StepId) -> Step {
    repo.get_step(&id).await.unwrap().unwrap()
}

/// Complete a row directly, as a step write that has already committed.
async fn complete_row(repo: &PgJobs, id: StepId) {
    let mut row = step(repo, id).await;
    row.status = StepStatus::Completed;
    repo.update_step(&row).await.unwrap();
}

/// Every frame event and every STEP_UPDATED for `job`, in record order.
async fn ledger(db: &TestDb, job: JobId) -> Vec<(Uuid, DateTime<Utc>, String, Value)> {
    sqlx::query_as(
        "SELECT event_id, timestamp, kind, payload FROM event_outbox
         WHERE payload->>'job_id' = $1 AND kind IN ($2, $3, $4) ORDER BY id",
    )
    .bind(job.to_string())
    .bind(STATION_FRAME_PUSHED)
    .bind(STATION_FRAME_POPPED)
    .bind(STEP_UPDATED)
    .fetch_all(&db.pool)
    .await
    .unwrap()
}

/// The stack the log rebuilds: the frame events replayed in record order.
async fn rebuilt(db: &TestDb, job: JobId) -> Vec<boss_jobs::station_frames::StationFrame> {
    let events: Vec<Event> = ledger(db, job)
        .await
        .into_iter()
        .filter(|(_, _, kind, _)| kind != STEP_UPDATED)
        .map(|(id, timestamp, kind, payload)| Event {
            id,
            timestamp,
            source: "jobs".into(),
            kind,
            payload,
        })
        .collect();
    replay(job, &events).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_frames_terminal_pops_it_skips_its_other_terminal_and_a_retry_reads_the_same_pop() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    station(&db, None).await;
    let (job, _) = packet(&repo).await;
    let (push, frame) = admit(&repo, job).await;
    let [inspect, finish, refuse] = frame.step_ids[..] else {
        panic!("three admitted steps: {:?}", frame.step_ids)
    };
    complete_row(&repo, inspect).await;
    complete_row(&repo, finish).await;

    let popped = repo
        .return_station_frame_at(&job, finish, &stamp())
        .await
        .unwrap()
        .expect("a completed terminal of the open frame returns it");
    assert_eq!(
        popped,
        FramePopped {
            job_id: job,
            frame_id: push,
            terminal_step_id: finish,
            outcome: "done".into(),
            parent_route: None,
        }
    );
    assert_eq!(
        step(&repo, refuse).await.status,
        StepStatus::Skipped,
        "the frame's other terminal is skipped in the pop's transaction"
    );
    let after = ledger(&db, job).await;
    let kinds: Vec<_> = after.iter().map(|(_, _, kind, _)| kind.as_str()).collect();
    assert_eq!(
        kinds,
        vec![STATION_FRAME_PUSHED, STEP_UPDATED, STATION_FRAME_POPPED],
        "the skip's event, then the pop"
    );
    assert_eq!(after[1].3["id"], json!(refuse));
    assert_eq!(after[1].3["status"], json!("skipped"));

    // The log rebuilds the stack the writer judged.
    let stack = rebuilt(&db, job).await;
    assert_eq!(stack.len(), 1);
    assert_eq!(stack[0].id, push);
    assert_eq!(stack[0].returned.as_ref().unwrap().returned, popped);

    // A retry reads the recorded pop and writes nothing.
    let again = repo
        .return_station_frame_at(&job, finish, &stamp())
        .await
        .unwrap();
    assert_eq!(again, Some(popped));
    assert_eq!(ledger(&db, job).await, after);

    // The other terminal cannot return a frame already returned.
    let mut row = step(&repo, refuse).await;
    row.status = StepStatus::Completed;
    repo.update_step(&row).await.unwrap();
    let error = repo
        .return_station_frame_at(&job, refuse, &stamp())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("already returned"), "{error}");
    assert_eq!(ledger(&db, job).await, after);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_step_that_is_no_frames_terminal_returns_nothing_and_writes_nothing() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    station(&db, None).await;
    let (job, own) = packet(&repo).await;
    let (_, frame) = admit(&repo, job).await;
    complete_row(&repo, frame.step_ids[0]).await;
    let before = ledger(&db, job).await;

    for id in [own, frame.step_ids[0]] {
        assert_eq!(
            repo.return_station_frame_at(&job, id, &stamp())
                .await
                .unwrap(),
            None,
            "{id} is the packet's own step or a frame step that is not a terminal"
        );
    }
    assert_eq!(ledger(&db, job).await, before);
    assert_eq!(
        step(&repo, frame.step_ids[2]).await.status,
        StepStatus::Pending
    );
}

/// D4: a frame whose return the contract refuses is not returned, and the
/// refusal leaves the frame as it was: no skip, no pop — its only write is
/// the terminal's named wait (dbcc0fed clause 4). The publication
/// lint refuses a contract naming a required packet field today (no packet
/// output is guaranteed yet), so the requirement is written onto the
/// stored row here: the writer judges the row it is pinned to, whatever
/// the lint admitted when it was published.
#[tokio::test(flavor = "multi_thread")]
async fn a_pop_the_return_contract_refuses_writes_nothing() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    station(&db, None).await;
    let pinned = sqlx::query(
        "UPDATE workflows
            SET metadata = jsonb_set(metadata, '{returns,outcomes,0,required_fields}',
                                     '[\"return_output.verdict\"]')
          WHERE kind = $1 AND status = 'active'",
    )
    .bind(workflow(None).kind)
    .execute(&db.pool)
    .await
    .unwrap();
    assert_eq!(pinned.rows_affected(), 1);
    let (job, _) = packet(&repo).await;
    let (_, frame) = admit(&repo, job).await;
    complete_row(&repo, frame.step_ids[0]).await;
    complete_row(&repo, frame.step_ids[1]).await;
    let before = ledger(&db, job).await;

    let error = repo
        .return_station_frame_at(&job, frame.step_ids[1], &stamp())
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("requires packet field `return_output.verdict`"),
        "{error}"
    );
    // No skip and no pop: the ONE write is the terminal's named wait
    // (dbcc0fed clause 4), a single STEP_UPDATED of the terminal itself.
    let after = ledger(&db, job).await;
    assert_eq!(
        after[..before.len()],
        before[..],
        "nothing before it changed"
    );
    let added = &after[before.len()..];
    assert_eq!(added.len(), 1, "one write: {added:?}");
    assert_eq!(added[0].2, STEP_UPDATED);
    assert_eq!(added[0].3["step_id"], json!(frame.step_ids[1].to_string()));
    assert_eq!(
        added[0].3["metadata"][boss_jobs::station_returns::HELD_FOR_RETURN]["missing"],
        json!(["return_output.verdict"])
    );
    assert_eq!(
        step(&repo, frame.step_ids[2]).await.status,
        StepStatus::Pending
    );
    assert!(rebuilt(&db, job).await[0].returned.is_none());
}

/// THE GUARANTEE AND ITS WRITER (dbcc0fed, design ac03ddee D9(b)): a
/// contract field that `metadata.packet_outputs` copies from a required
/// field of the terminal itself publishes through the real reconcile
/// door, and the pop writes it onto the packet — with its JOB_UPDATED —
/// in the transaction that returns the frame.
#[tokio::test(flavor = "multi_thread")]
async fn a_declared_return_output_publishes_and_its_pop_writes_it_to_the_packet() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let mut protocol = workflow(Some("return_output.verdict"));
    protocol.steps[1].fields.push(StepField {
        required: true,
        ..StepField::new("verdict", "string")
    });
    protocol.metadata["packet_outputs"] = json!([
        {"step": "finish", "field": "verdict", "packet_field": "return_output.verdict"}
    ]);
    station_with(&db, protocol).await;
    let (job, _) = packet(&repo).await;
    let (_, frame) = admit(&repo, job).await;
    complete_row(&repo, frame.step_ids[0]).await;
    let mut finish = step(&repo, frame.step_ids[1]).await;
    finish.status = StepStatus::Completed;
    if !finish.metadata.is_object() {
        finish.metadata = json!({});
    }
    finish.metadata["verdict"] = json!("accepted");
    repo.update_step(&finish).await.unwrap();

    let popped = repo
        .return_station_frame_at(&job, frame.step_ids[1], &stamp())
        .await
        .unwrap()
        .expect("the finish terminal returns its frame");
    assert_eq!(popped.outcome, "done");
    let packet = repo.get_job(&job).await.unwrap().unwrap();
    assert_eq!(packet.metadata["return_output.verdict"], json!("accepted"));
    let recorded: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM event_outbox
          WHERE kind = $1 AND payload::text LIKE $2 AND payload::text LIKE '%return_output.verdict%'",
    )
    .bind(JOB_UPDATED)
    .bind(format!("%{job}%"))
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        recorded, 1,
        "the packet write is recorded once, with the pop"
    );
    assert!(rebuilt(&db, job).await[0].returned.is_some());
}

/// A stack pops from the top: an outer frame cannot return while a frame
/// admitted after it is still open.
#[tokio::test(flavor = "multi_thread")]
async fn an_outer_frame_cannot_return_over_an_open_inner_frame() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    station(&db, None).await;
    let (job, _) = packet(&repo).await;
    let (outer_push, outer) = admit(&repo, job).await;
    let (inner_push, inner) = admit(&repo, job).await;
    complete_row(&repo, outer.step_ids[0]).await;
    complete_row(&repo, outer.step_ids[1]).await;

    let error = repo
        .return_station_frame_at(&job, outer.step_ids[1], &stamp())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("still open"), "{error}");

    complete_row(&repo, inner.step_ids[0]).await;
    complete_row(&repo, inner.step_ids[2]).await;
    let inner_pop = repo
        .return_station_frame_at(&job, inner.step_ids[2], &stamp())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (inner_pop.frame_id, inner_pop.outcome.as_str()),
        (inner_push, "refused")
    );
    let outer_pop = repo
        .return_station_frame_at(&job, outer.step_ids[1], &stamp())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (outer_pop.frame_id, outer_pop.outcome.as_str()),
        (outer_push, "done")
    );

    let stack = rebuilt(&db, job).await;
    assert_eq!(
        stack
            .iter()
            .map(|f| f.returned.as_ref().map(|r| r.returned.clone()))
            .collect::<Vec<_>>(),
        vec![Some(outer_pop), Some(inner_pop)]
    );
}

fn ceo() -> String {
    serde_json::to_string(&User {
        id: "emp-cto".into(),
        role: "ceo".into(),
        access_tier: AccessTier::Operator,
        territory_account_ids: vec![],
        direct_report_ids: vec![],
        department: None,
    })
    .unwrap()
}

fn app(db: &TestDb) -> Router {
    let jobs = Arc::new(PgJobs::new(db.pool.clone()));
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let publisher = DomainPublisher::new(bus_dyn, "jobs");
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("ceo", Action::Read, Resource::job(), Scope::All)
            .allow("ceo", Action::Update, Resource::job(), Scope::All)
            .allow("ceo", Action::Update, Resource::step(), Scope::All)
            .build(),
    );
    router(JobsApiState {
        step_registry: Arc::new(StepRegistry::v1()),
        kind_registry: Some(
            Arc::new(PgWorkflows::for_fixture(db.pool.clone())) as Arc<dyn WorkflowRegistry>
        ),
        ..JobsApiState::minimal(
            jobs,
            bus,
            publisher,
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    })
}

async fn complete(app: &Router, job: JobId, step: StepId) -> (u16, String) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/jobs/{job}/steps/{step}"))
                .header("content-type", "application/json")
                .header("x-boss-user", ceo())
                .body(Body::from(json!({"status": "completed"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status().as_u16();
    let body = http_body_util::BodyExt::collect(resp.into_body())
        .await
        .unwrap()
        .to_bytes();
    (status, String::from_utf8_lossy(&body).into_owned())
}

/// THE REAL DOOR: completing a frame's steps through `PUT
/// /api/jobs/{id}/steps/{step}` readies the frame's terminals off its own
/// pinned protocol, and completing one returns the frame with no other
/// call.
#[tokio::test(flavor = "multi_thread")]
async fn completing_a_frames_terminal_through_the_step_door_returns_the_frame() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    station(&db, None).await;
    let (job, _) = packet(&repo).await;
    let (push, frame) = admit(&repo, job).await;
    let app = app(&db);

    let (status, body) = complete(&app, job, frame.step_ids[0]).await;
    assert!((200..300).contains(&status), "{status} {body}");
    assert!(
        rebuilt(&db, job).await[0].returned.is_none(),
        "a step that is no terminal returns nothing"
    );
    let (status, body) = complete(&app, job, frame.step_ids[1]).await;
    assert!((200..300).contains(&status), "{status} {body}");

    let stack = rebuilt(&db, job).await;
    let returned = &stack[0]
        .returned
        .as_ref()
        .expect("the door returned the frame")
        .returned;
    assert_eq!(
        (
            returned.frame_id,
            returned.terminal_step_id,
            returned.outcome.as_str()
        ),
        (push, frame.step_ids[1], "done")
    );
    assert_eq!(
        step(&repo, frame.step_ids[2]).await.status,
        StepStatus::Skipped
    );
}

/// The packet's steps as the served read answers them.
async fn served_steps(app: &Router, job: JobId) -> Vec<Value> {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/jobs/{job}/steps"))
                .header("x-boss-user", ceo())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let body = http_body_util::BodyExt::collect(resp.into_body())
        .await
        .unwrap()
        .to_bytes();
    let read: Value = serde_json::from_slice(&body).unwrap();
    let rows = read.get("data").cloned().unwrap_or(read);
    rows.as_array().cloned().expect("the steps read is a list")
}

/// The served `held_for_return` of one step, `Null` when it has none.
async fn held_for_return(app: &Router, job: JobId, id: StepId) -> Value {
    served_steps(app, job)
        .await
        .into_iter()
        .find(|row| row["id"] == json!(id.to_string()))
        .expect("the served read holds the step")["metadata"]
        [boss_jobs::station_returns::HELD_FOR_RETURN]
        .clone()
}

/// CLAUSE 4 (dbcc0fed, design ac03ddee D4): a frame whose return the
/// contract refuses for a missing packet field does not pop, and the
/// packet STANDS AT THE STATION WITH A NAMED WAIT — its completed terminal
/// names the outcome, the missing field, the frame and the station in the
/// served read, written through the real step door. A re-send still
/// missing the field keeps the wait's instant; once the field is on the
/// packet, a re-send pops the frame and the wait is gone.
#[tokio::test(flavor = "multi_thread")]
async fn a_frame_missing_a_contract_field_names_it_at_the_station() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    station(&db, None).await;
    let pinned = sqlx::query(
        "UPDATE workflows
            SET metadata = jsonb_set(metadata, '{returns,outcomes,0,required_fields}',
                                     '[\"return_output.verdict\"]')
          WHERE kind = $1 AND status = 'active'",
    )
    .bind(workflow(None).kind)
    .execute(&db.pool)
    .await
    .unwrap();
    assert_eq!(pinned.rows_affected(), 1);
    let (job, _) = packet(&repo).await;
    let (push, frame) = admit(&repo, job).await;
    let app = app(&db);
    let terminal = frame.step_ids[1];

    let (status, body) = complete(&app, job, frame.step_ids[0]).await;
    assert!((200..300).contains(&status), "{status} {body}");
    let (status, body) = complete(&app, job, terminal).await;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("return_output.verdict"), "{body}");

    // The frame stays: no pop, its other terminal still open (the door
    // readied it off the pinned protocol; nothing skipped it).
    assert!(rebuilt(&db, job).await[0].returned.is_none());
    assert!(matches!(
        step(&repo, frame.step_ids[2]).await.status,
        StepStatus::Pending | StepStatus::Ready
    ));

    // ... and the packet names the missing field at the station.
    let held = held_for_return(&app, job, terminal).await;
    assert_eq!(held["outcome"], "done", "{held}");
    assert_eq!(held["missing"], json!(["return_output.verdict"]), "{held}");
    assert_eq!(held["frame"], json!(push.to_string()), "{held}");
    assert_eq!(held["station"], json!(frame.station), "{held}");
    let since = held["since"]
        .as_str()
        .expect("the wait says since when")
        .to_owned();

    // A re-send still missing the field is refused again and keeps the instant.
    let (status, body) = complete(&app, job, terminal).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(
        held_for_return(&app, job, terminal).await["since"],
        json!(since)
    );

    // The field arrives on the packet; the re-send pops and the wait is gone.
    sqlx::query(
        "UPDATE jobs SET metadata = metadata || '{\"return_output.verdict\": \"pass\"}'::jsonb
          WHERE id::text = $1",
    )
    .bind(job.to_string())
    .execute(&db.pool)
    .await
    .unwrap();
    let (status, body) = complete(&app, job, terminal).await;
    assert!((200..300).contains(&status), "{status} {body}");
    assert!(
        rebuilt(&db, job).await[0].returned.is_some(),
        "the frame returned"
    );
    assert_eq!(
        held_for_return(&app, job, terminal).await,
        Value::Null,
        "the wait is cleared"
    );
}
