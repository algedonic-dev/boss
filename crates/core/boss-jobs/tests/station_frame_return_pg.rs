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

use std::collections::BTreeSet;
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
const TOP: &str = "frame-return-top";
const ENCLOSING: &str = "frame-return-enclosing";
const ABOVE_TARGET: &str = "routed-above";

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
    publish_admission_station(db, STATION, "frame-return-display-name", &kind, parent).await;
}

async fn publish_admission_station(
    db: &TestDb,
    id: &str,
    name: &str,
    kind: &str,
    parent: Option<&str>,
) {
    let stamp = stamp();
    let stations = PgStations::new(db.pool.clone());
    let spec = StationSpec {
        id: Some(id.into()),
        parent: parent.map(str::to_owned),
        admits_with: Some(kind.into()),
        mode: Some(StationMode::Standing),
        ..StationSpec::draft(
            name,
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
    let draft = routing_stations(db).await;
    let stamp = stamp();
    let stations = PgStations::new(db.pool.clone());
    let staged = stations.stage_routing_draft(&draft, &stamp).await.unwrap();
    let published = stations
        .publish_routing(ROUTING_PARENT, draft.version, staged, &stamp)
        .await
        .unwrap();
    (draft, published)
}

/// The parent, its two children and their protocols, with the parent's
/// first route set drafted and NOT yet staged or published.
async fn routing_stations(db: &TestDb) -> StationRouteSet {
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
    StationRouteSet {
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
            returns_as: None,
        })
        .collect(),
    }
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

/// PUBLISHING A ROUTE SET MOVES NO PACKET THAT ALREADY RETURNED, AND THE
/// PARENT'S FIRST PUBLICATION NAMES EACH ONE (design a46cd727 points 3
/// and 4, build order 3). A child that returned before its parent had
/// any routes recorded no route on its pop and nothing since has read
/// one, so the publisher is told rather than the packet moved.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_publication_moves_no_returned_packet_and_names_each_one() {
    let db = TestDb::new().await;
    let draft = routing_stations(&db).await;
    let repo = PgJobs::new(db.pool.clone());
    let stamp = stamp();
    let none_yet = repo.standing_without_route(ROUTING_PARENT).await.unwrap();
    assert_eq!(
        json!(none_yet),
        json!({"packets": [], "total": 0, "read_whole": true})
    );

    // Returned before the parent had any routes: it stands there.
    let (standing, child) = nested_terminal(&repo).await;
    let receipt = repo
        .return_station_frame_at(&standing, child.step_ids[2], &stamp)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(receipt.parent_route, None);
    // The packet itself says so, with no publication to name.
    let frames = rebuilt(&db, standing).await;
    let pop = frames[1].returned.clone().unwrap();
    assert_eq!(
        step(&repo, child.step_ids[2]).await.metadata["held_for_parent_route"],
        json!({"station": ROUTING_PARENT, "child": STATION, "outcome": "refused",
            "pop_event": pop.event_id, "since": stamp.timestamp.to_rfc3339(),
            "frame": frames[0].id})
    );
    // Still at work in the child: it stands at the child, not the parent.
    let (working, _) = nested_terminal(&repo).await;
    let before = (ledger(&db, standing).await, ledger(&db, working).await);

    let stations = PgStations::new(db.pool.clone());
    let staged = stations.stage_routing_draft(&draft, &stamp).await.unwrap();
    stations
        .publish_routing(ROUTING_PARENT, draft.version, staged, &stamp)
        .await
        .unwrap();

    // Nothing moved: the publication wrote no frame or step event.
    assert_eq!(
        (ledger(&db, standing).await, ledger(&db, working).await),
        before
    );
    let frames = rebuilt(&db, standing).await;
    let [parent, returned] = frames.as_slice() else {
        panic!("the standing packet must keep its two frames: {frames:?}");
    };
    assert!(parent.returned.is_none());
    let pop = returned.returned.as_ref().unwrap();
    let read = repo.standing_without_route(ROUTING_PARENT).await.unwrap();
    assert_eq!(
        json!(read),
        json!({"read_whole": true, "total": 1, "packets": [{
            "job_id": standing, "child": STATION, "frame": returned.id,
            "outcome": "refused", "pop_event": pop.event_id, "since": pop.at,
        }]})
    );
    // The read is the parent's: nobody stands at the child station.
    assert_eq!(
        json!(repo.standing_without_route(STATION).await.unwrap()),
        json!({"packets": [], "total": 0, "read_whole": true})
    );
}

/// The parent's own protocol may still carry the packet on. Its return
/// ends the wait, so no finished packet keeps saying that it stands.
#[tokio::test(flavor = "multi_thread")]
async fn a_wait_with_no_routes_ends_when_the_parent_returns() {
    let db = TestDb::new().await;
    routing_stations(&db).await;
    let repo = PgJobs::new(db.pool.clone());
    let (job, _) = packet(&repo).await;
    let parent = repo
        .admit_station_frame_at(&job, ROUTING_PARENT, Uuid::new_v4(), &stamp())
        .await
        .unwrap()
        .unwrap();
    let (_, child) = admit(&repo, job).await;
    for id in [child.step_ids[0], child.step_ids[2]] {
        complete_row(&repo, id).await;
    }
    repo.return_station_frame_at(&job, child.step_ids[2], &stamp())
        .await
        .unwrap()
        .unwrap();
    let wait = async || {
        let terminal = step(&repo, child.step_ids[2]).await;
        terminal.metadata.get("held_for_parent_route").cloned()
    };
    assert_eq!(wait().await.unwrap()["station"], ROUTING_PARENT);
    for id in &parent.step_ids[..2] {
        complete_row(&repo, *id).await;
    }
    repo.return_station_frame_at(&job, parent.step_ids[1], &stamp())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(wait().await, None);
    let read = repo.standing_without_route(ROUTING_PARENT).await.unwrap();
    assert_eq!(read.total, 0);
}

/// A packet whose outcome the live set does not route stands at the
/// parent too, naming the publication its pop read; one the set routed
/// stands nowhere (design a46cd727 point 3).
#[tokio::test(flavor = "multi_thread")]
async fn a_publication_names_an_unrouted_return_and_not_a_routed_one() {
    let db = TestDb::new().await;
    let (mut draft, _) = routing_fixture(&db).await;
    let repo = PgJobs::new(db.pool.clone());
    let stamp = stamp();
    let (routed, child) = nested_terminal(&repo).await;
    repo.return_station_frame_at(&routed, child.step_ids[2], &stamp)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        json!(repo.standing_without_route(ROUTING_PARENT).await.unwrap()),
        json!({"packets": [], "total": 0, "read_whole": true})
    );

    // v2 drops the `refused` row (the station's protocol drops the outcome
    // so the set still validates); the frame admitted earlier can still
    // return it.
    let (unrouted, child) = nested_terminal(&repo).await;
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
    repo.return_station_frame_at(&unrouted, child.step_ids[2], &stamp)
        .await
        .unwrap()
        .unwrap();
    let frames = rebuilt(&db, unrouted).await;
    let pop = frames[1].returned.as_ref().unwrap();
    assert_eq!(
        json!(repo.standing_without_route(ROUTING_PARENT).await.unwrap()),
        json!({"read_whole": true, "total": 1, "packets": [{
            "job_id": unrouted, "child": STATION, "frame": frames[1].id,
            "outcome": "refused", "pop_event": pop.event_id, "since": pop.at,
            "publication": published, "version": 2,
        }]})
    );
}

/// A child of `ROUTING_PARENT` returned before the parent had any routes.
async fn stand(repo: &PgJobs) -> JobId {
    let (job, child) = nested_terminal(repo).await;
    repo.return_station_frame_at(&job, child.step_ids[2], &stamp())
        .await
        .unwrap()
        .unwrap();
    job
}

/// Packets at work in the parent never crowd out the one that stands
/// there, and a closed one is not named (e8ff389d, A2).
#[tokio::test(flavor = "multi_thread")]
async fn packets_at_work_do_not_hide_the_one_that_stands() {
    let db = TestDb::new().await;
    routing_stations(&db).await;
    let repo = PgJobs::new(db.pool.clone());
    let mut jobs = Vec::new();
    for _ in 0..=boss_jobs::station_frames::STANDING_READ_BOUND {
        let (job, _) = packet(&repo).await;
        repo.admit_station_frame_at(&job, ROUTING_PARENT, Uuid::new_v4(), &stamp())
            .await
            .unwrap()
            .unwrap();
        jobs.push(job);
    }
    // The last by id: the read used to stop before reaching it.
    let last = jobs
        .into_iter()
        .max_by_key(|job| *job.inner().as_uuid())
        .unwrap();
    let (_, child) = admit(&repo, last).await;
    complete_row(&repo, child.step_ids[0]).await;
    complete_row(&repo, child.step_ids[2]).await;
    repo.return_station_frame_at(&last, child.step_ids[2], &stamp())
        .await
        .unwrap()
        .unwrap();
    let closed = stand(&repo).await;
    sqlx::query("UPDATE jobs SET status = 'cancelled' WHERE id = $1")
        .bind(*closed.inner().as_uuid())
        .execute(&db.pool)
        .await
        .unwrap();

    let read = json!(repo.standing_without_route(ROUTING_PARENT).await.unwrap());
    assert_eq!(read["packets"].as_array().unwrap().len(), 1, "{read}");
    assert_eq!(read["packets"][0]["job_id"], json!(last));
    assert_eq!(read["total"], 1);
    assert_eq!(read["read_whole"], true);
}

/// More standing than one read judges: the answer lists the bound and
/// counts them all.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_past_its_bound_says_how_many_stand() {
    use boss_jobs::station_frames::STANDING_READ_BOUND;
    let db = TestDb::new().await;
    routing_stations(&db).await;
    let repo = PgJobs::new(db.pool.clone());
    for _ in 0..=STANDING_READ_BOUND {
        stand(&repo).await;
    }
    let read = repo.standing_without_route(ROUTING_PARENT).await.unwrap();
    assert_eq!(read.packets.len(), STANDING_READ_BOUND);
    assert_eq!(read.total, STANDING_READ_BOUND + 1);
    assert!(!read.read_whole);
}

/// One packet whose frame evidence is damaged is named as unread, and
/// the others are still answered (e8ff389d, A4).
#[tokio::test(flavor = "multi_thread")]
async fn a_damaged_packet_is_named_unread_and_hides_no_other() {
    let db = TestDb::new().await;
    routing_stations(&db).await;
    let repo = PgJobs::new(db.pool.clone());
    let damaged = stand(&repo).await;
    let sound = stand(&repo).await;
    sqlx::query(
        "UPDATE event_outbox SET dead_lettered_at = now()
          WHERE kind = 'jobs.job.station_frame_popped' AND payload->>'job_id' = $1",
    )
    .bind(damaged.to_string())
    .execute(&db.pool)
    .await
    .unwrap();
    let read = repo.standing_without_route(ROUTING_PARENT).await.unwrap();
    let named: Vec<JobId> = read.packets.iter().map(|packet| packet.job_id).collect();
    assert_eq!(named, [sound]);
    let [unread] = read.unread.as_slice() else {
        panic!("the damaged packet must be named: {read:?}");
    };
    assert_eq!(unread.job_id, damaged);
    assert!(unread.why.contains("undeliverable"), "{}", unread.why);
    assert_eq!((read.total, read.read_whole), (2, false));
}

/// A hand-off the return resumes leaves nobody standing and no wait while
/// a step after it is open; one that was skipped resumes nothing, so its
/// packet stands and says so (e8ff389d, A5). One that resumed and opened
/// nothing leaves its packet standing too (89723c2c).
#[tokio::test(flavor = "multi_thread")]
async fn only_a_hand_off_that_resumed_takes_the_packet_on() {
    use boss_jobs::station_frames::{AT_STATION, HandOff};
    let db = TestDb::new().await;
    routing_stations(&db).await;
    let repo = PgJobs::new(db.pool.clone());
    let mut standing: BTreeSet<String> = BTreeSet::new();
    for (skipped, goes_on) in [(false, true), (true, true), (false, false)] {
        let (job, _) = packet(&repo).await;
        repo.admit_station_frame_at(&job, ROUTING_PARENT, Uuid::new_v4(), &stamp())
            .await
            .unwrap()
            .unwrap();
        let mut own = Step::new(job, AT_STATION, "Hand off", 90);
        own.spec_slug = Some("hand-off".into());
        own.status = StepStatus::Ready;
        own.metadata = json!({"station": STATION});
        repo.add_step(&own).await.unwrap();
        let HandOff::Admitted(child) = repo
            .hand_off_to_station_at(&job, own.id, &stamp())
            .await
            .unwrap()
        else {
            panic!("the hand-off was refused");
        };
        if goes_on {
            let mut after = Step::new(job, "task", "After the hand-off", 91);
            after.spec_slug = Some("after".into());
            after.status = StepStatus::Ready;
            repo.add_step(&after).await.unwrap();
        }
        if skipped {
            sqlx::query("UPDATE steps SET status = 'skipped' WHERE id = $1")
                .bind(*own.id.inner().as_uuid())
                .execute(&db.pool)
                .await
                .unwrap();
        }
        complete_row(&repo, child.step_ids[0]).await;
        complete_row(&repo, child.step_ids[2]).await;
        repo.return_station_frame_at(&job, child.step_ids[2], &stamp())
            .await
            .unwrap()
            .unwrap();
        let read = repo.standing_without_route(ROUTING_PARENT).await.unwrap();
        // Each packet that stands stays named beside the next.
        if skipped || !goes_on {
            standing.insert(job.to_string());
        }
        let named = read.packets.iter().map(|packet| packet.job_id.to_string());
        assert_eq!(named.collect::<BTreeSet<_>>(), standing);
        assert_eq!(read.total, standing.len());
        let wait = &step(&repo, child.step_ids[2]).await.metadata["held_for_parent_route"];
        assert_eq!(wait.is_object(), skipped, "{wait}");
    }
}

/// A RETURN IN FLIGHT IS NEVER MISSED (e8ff389d, A1). The return read "no
/// live routes" and has not committed when the publication starts: the
/// publication waits for it, so its answer names the packet.
#[tokio::test(flavor = "multi_thread")]
async fn a_publication_waits_for_a_return_that_read_no_routes() {
    let db = TestDb::new().await;
    let draft = routing_stations(&db).await;
    let repo = PgJobs::new(db.pool.clone());
    let (job, child) = nested_terminal(&repo).await;
    let stations = PgStations::new(db.pool.clone());
    let staged = stations
        .stage_routing_draft(&draft, &stamp())
        .await
        .unwrap();
    // Hold the return open between its read of the routes and its commit.
    sqlx::raw_sql(
        "CREATE FUNCTION hold_the_pop() RETURNS trigger AS $$ BEGIN
             IF NEW.kind = 'jobs.job.station_frame_popped' THEN
                 PERFORM pg_advisory_xact_lock(424242);
             END IF; RETURN NEW; END $$ LANGUAGE plpgsql;
         CREATE TRIGGER aaa_hold_the_pop BEFORE INSERT ON event_outbox
             FOR EACH ROW EXECUTE FUNCTION hold_the_pop();",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let mut gate = db.pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(424242)")
        .execute(&mut *gate)
        .await
        .unwrap();
    // Backends of THIS database waiting for an advisory lock.
    let waiting = async |expected: i64| {
        for _ in 0..500 {
            let now: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted
                    AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
            )
            .fetch_one(&db.pool)
            .await
            .unwrap();
            if now == expected {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        false
    };
    let popping = tokio::spawn({
        let repo = PgJobs::new(db.pool.clone());
        let terminal = child.step_ids[2];
        async move { repo.return_station_frame_at(&job, terminal, &stamp()).await }
    });
    assert!(waiting(1).await, "the return never reached its pop");
    let publishing = tokio::spawn({
        let stations = PgStations::new(db.pool.clone());
        let version = draft.version;
        async move {
            stations
                .publish_routing(ROUTING_PARENT, version, staged, &stamp())
                .await
        }
    });
    assert!(
        waiting(2).await,
        "the publication did not wait for the return"
    );
    assert!(
        stations
            .live_routing(ROUTING_PARENT)
            .await
            .unwrap()
            .is_none()
    );
    gate.commit().await.unwrap();
    let popped = popping.await.unwrap().unwrap().unwrap();
    publishing.await.unwrap().unwrap();
    assert_eq!(popped.parent_route, None);
    let read = repo.standing_without_route(ROUTING_PARENT).await.unwrap();
    let named: Vec<JobId> = read.packets.iter().map(|packet| packet.job_id).collect();
    assert_eq!(named, [job]);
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

#[tokio::test(flavor = "multi_thread")]
async fn a_routed_return_refuses_a_target_moved_to_another_parent() {
    let db = TestDb::new().await;
    routing_fixture(&db).await;
    let repo = PgJobs::new(db.pool.clone());
    let (job, child) = nested_terminal(&repo).await;
    let app = app(&db);
    let before_ledger = ledger(&db, job).await;
    let before_steps = served_steps(&app, job).await;

    let stations = PgStations::new(db.pool.clone());
    let stamp = stamp();
    let mut new_parent = StationSpec::draft(
        ENCLOSING,
        ENCLOSING,
        StationKind::Group,
        StationPredicate::default(),
        stamp.timestamp,
    );
    new_parent.status = boss_jobs::registry::WorkflowStatus::Active;
    new_parent.id = Some(ENCLOSING.into());
    new_parent.mode = Some(StationMode::Standing);
    stations
        .publish_declared(new_parent, stamp.actor(), stamp.timestamp)
        .await
        .unwrap();
    let mut target = stations.get_active(ROUTING_TARGET).await.unwrap();
    target.version += 1;
    target.parent = Some(ENCLOSING.into());
    stations
        .publish_declared(target, stamp.actor(), stamp.timestamp)
        .await
        .unwrap();

    // The terminal was already recorded; this re-send settles its return.
    let (status, body) = complete(&app, job, child.step_ids[2]).await;
    assert_eq!(status, 409, "{body}");
    assert!(
        body.contains(&format!(
            "routed station {ROUTING_TARGET} is no longer a child of {ROUTING_PARENT}"
        )),
        "{body}"
    );
    assert_eq!(ledger(&db, job).await, before_ledger);
    assert_eq!(served_steps(&app, job).await, before_steps);
}

/// Design a46cd727 point 1: a `return` row names the outcome the parent
/// returns. A set holding one is staged and judged by the parent's own
/// contract, and goes live through the ordinary door now that the frame
/// pop applies it (order 2; aae79d4d).
#[tokio::test(flavor = "multi_thread")]
async fn a_set_that_returns_the_parent_goes_live_by_its_contract() {
    let db = TestDb::new().await;
    let (mut draft, _) = routing_fixture(&db).await;
    let stations = PgStations::new(db.pool.clone());
    let stamp = stamp();
    let mut enclosing = StationSpec::draft(
        ENCLOSING,
        ENCLOSING,
        StationKind::Group,
        StationPredicate::default(),
        stamp.timestamp,
    );
    enclosing.status = boss_jobs::registry::WorkflowStatus::Active;
    enclosing.id = Some(ENCLOSING.into());
    enclosing.mode = Some(StationMode::Standing);
    stations
        .publish_declared(enclosing, stamp.actor(), stamp.timestamp)
        .await
        .unwrap();
    let mut parent = stations.get_active(ROUTING_PARENT).await.unwrap();
    parent.version += 1;
    parent.parent = Some(ENCLOSING.into());
    stations
        .publish_declared(parent, stamp.actor(), stamp.timestamp)
        .await
        .unwrap();

    draft.version = 2;
    draft.rules[1].to = "return".into();
    for (named, why) in [(None, "`as`"), (Some("shipped"), "`shipped`")] {
        draft.rules[1].returns_as = named.map(str::to_owned);
        let refused = stations
            .stage_routing_draft(&draft, &stamp)
            .await
            .unwrap_err()
            .to_string();
        assert!(refused.contains(why), "{refused}");
    }
    draft.rules[1].returns_as = Some("done".into());
    let staged = stations.stage_routing_draft(&draft, &stamp).await.unwrap();
    assert_eq!(
        stations.get_routing_draft(ROUTING_PARENT, 2).await.unwrap(),
        Some(draft.clone()),
        "the recorded draft keeps the parent's outcome"
    );

    let published = stations
        .publish_routing(ROUTING_PARENT, 2, staged, &stamp)
        .await
        .unwrap();
    assert_eq!(
        stations.live_routing(ROUTING_PARENT).await.unwrap(),
        Some((published, draft))
    );
}

/// A parent protocol a `return` route can finish: one working step, then
/// two terminals that record an outcome and ask nobody for anything.
fn returning_protocol(kind: &str, owner: &str) -> WorkflowSpec {
    let terminal = |outcome: &str, kind: &str| StepSpec {
        title: outcome.into(),
        kind: "outcome".into(),
        ready_when: "steps.intake.done".into(),
        metadata_defaults: json!({"outcome_kind": kind}),
        terminal: Some(Terminal {
            outcome: outcome.into(),
        }),
        ..Default::default()
    };
    let mut spec = WorkflowSpec::platform_seed(
        kind,
        "Returning parent",
        "test",
        vec!["custom".into()],
        vec![
            StepSpec {
                title: "intake".into(),
                kind: "task".into(),
                ready_when: "true".into(),
                ..Default::default()
            },
            terminal("tested", "completed"),
            terminal("failed", "failed"),
        ],
    );
    spec.metadata = json!({
        "owner": owner,
        "returns": {
            "version": 1,
            "outcomes": [{"outcome": "tested"}, {"outcome": "failed"}]
        }
    });
    spec
}

async fn publish_routes(db: &TestDb, parent: &str, version: i32, rules: Value) -> Uuid {
    let stations = PgStations::new(db.pool.clone());
    let draft: StationRouteSet =
        serde_json::from_value(json!({"parent": parent, "version": version, "rules": rules}))
            .unwrap();
    let stamp = stamp();
    let staged = stations.stage_routing_draft(&draft, &stamp).await.unwrap();
    stations
        .publish_routing(parent, version, staged, &stamp)
        .await
        .unwrap()
}

/// TOP > ENCLOSING > {ROUTING_PARENT > STATION, ABOVE_TARGET}. The
/// parent returns both of the child's outcomes under its own names, and
/// the enclosing station routes those to ABOVE_TARGET. Answers the
/// parent's publication.
async fn returning_fixture(db: &TestDb, parent_protocol: WorkflowSpec) -> Uuid {
    let enclosing = returning_protocol("enclosing-intake", ENCLOSING);
    returning_fixture_of(db, enclosing, parent_protocol, workflow(None)).await
}

async fn returning_fixture_of(
    db: &TestDb,
    enclosing: WorkflowSpec,
    parent_protocol: WorkflowSpec,
    child_protocol: WorkflowSpec,
) -> Uuid {
    let stations = PgStations::new(db.pool.clone());
    let stamp = stamp();
    let mut above = workflow(None);
    above.kind = "above-target-intake".into();
    above.metadata["owner"] = json!(ABOVE_TARGET);
    let seeded = PgWorkflows::for_fixture(db.pool.clone())
        .bootstrap_reconcile(
            &[above.clone(), enclosing.clone(), parent_protocol.clone()],
            stamp.actor(),
            stamp.timestamp,
        )
        .await
        .unwrap();
    assert_eq!(seeded.inserted, 3, "every protocol is viable: {seeded:?}");
    for (name, parent, admits_with) in [
        (TOP, None, None),
        (ENCLOSING, Some(TOP), Some(&enclosing.kind)),
        (ABOVE_TARGET, Some(ENCLOSING), Some(&above.kind)),
        (ROUTING_PARENT, Some(ENCLOSING), Some(&parent_protocol.kind)),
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
        row.admits_with = admits_with.cloned();
        stations
            .publish_declared(row, stamp.actor(), stamp.timestamp)
            .await
            .unwrap();
    }
    station_with_parent(db, child_protocol, Some(ROUTING_PARENT)).await;
    publish_routes(
        db,
        ENCLOSING,
        1,
        json!([
            {"from": ROUTING_PARENT, "outcome": "tested", "to": ABOVE_TARGET},
            {"from": ROUTING_PARENT, "outcome": "failed", "to": ABOVE_TARGET},
            {"from": ABOVE_TARGET, "outcome": "done", "to": ROUTING_PARENT},
            {"from": ABOVE_TARGET, "outcome": "refused", "to": ROUTING_PARENT},
        ]),
    )
    .await;
    publish_routes(
        db,
        ROUTING_PARENT,
        1,
        json!([
            {"from": STATION, "outcome": "done", "to": "return", "as": "tested"},
            {"from": STATION, "outcome": "refused", "to": "return", "as": "failed"},
        ]),
    )
    .await
}

/// A packet three frames deep: the enclosing station and the parent, each
/// with its intake done when `worked`, and the child with `terminal`
/// completed.
async fn returning_packet(
    repo: &PgJobs,
    worked: bool,
    terminal: usize,
) -> (JobId, FramePushed, FramePushed, FramePushed) {
    let (job, _) = packet(repo).await;
    let mut outer = Vec::new();
    for station in [ENCLOSING, ROUTING_PARENT] {
        let frame = repo
            .admit_station_frame_at(&job, station, Uuid::new_v4(), &stamp())
            .await
            .unwrap()
            .unwrap();
        if worked {
            complete_row(repo, frame.step_ids[0]).await;
        }
        outer.push(frame);
    }
    let (_, child) = admit(repo, job).await;
    complete_row(repo, child.step_ids[0]).await;
    complete_row(repo, child.step_ids[terminal]).await;
    let parent = outer.pop().unwrap();
    (job, outer.pop().unwrap(), parent, child)
}

/// Design a46cd727 point 2 (aae79d4d, order 2): the child's pop, the
/// parent's terminal, the terminal not taken and the parent's pop land
/// together, and the station above routes the parent's outcome. A
/// redelivered return reads the recorded pop and writes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_return_route_returns_the_parent_and_the_station_above_routes_it() {
    let db = TestDb::new().await;
    let published =
        returning_fixture(&db, returning_protocol("returning-intake", ROUTING_PARENT)).await;
    let repo = PgJobs::new(db.pool.clone());
    for (terminal, child_outcome, taken, not_taken, outcome) in
        [(1, "done", 1, 2, "tested"), (2, "refused", 2, 1, "failed")]
    {
        let (job, _, parent, child) = returning_packet(&repo, true, terminal).await;
        let stamp = stamp();
        let receipt = repo
            .return_station_frame_at(&job, child.step_ids[terminal], &stamp)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(receipt.outcome, child_outcome);
        assert_eq!(
            json!(receipt.parent_route),
            json!({"parent": ROUTING_PARENT, "publication": published, "version": 1,
                "destination": {"kind": "return_to_enclosing_station", "as": outcome}})
        );

        let frames = rebuilt(&db, job).await;
        let [enclosing, parent_frame, child_frame, above] = frames.as_slice() else {
            panic!("expected the routed station above: {frames:?}");
        };
        assert!(enclosing.returned.is_none() && above.returned.is_none());
        assert_eq!(above.admitted.station, ABOVE_TARGET);
        assert_eq!(child_frame.returned.as_ref().unwrap().returned, receipt);
        let returned = &parent_frame.returned.as_ref().unwrap().returned;
        assert_eq!(returned.outcome, outcome);
        assert_eq!(returned.terminal_step_id, parent.step_ids[taken]);

        let completed = step(&repo, parent.step_ids[taken]).await;
        assert_eq!(completed.status, StepStatus::Completed);
        assert!(completed.completed_at.is_some() && completed.sign_offs.is_empty());
        assert_eq!(
            step(&repo, parent.step_ids[not_taken]).await.status,
            StepStatus::Skipped
        );
        assert!(
            step(&repo, child.step_ids[terminal])
                .await
                .metadata
                .get("held_for_parent_route")
                .is_none()
        );
        let marked: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM event_outbox
              WHERE kind = 'step.done.outcome' AND payload->>'step_id' = $1",
        )
        .bind(parent.step_ids[taken].to_string())
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(marked, 1, "the terminal's completion is a completion");

        let recorded = ledger(&db, job).await;
        assert_eq!(
            repo.return_station_frame_at(&job, child.step_ids[terminal], &stamp)
                .await
                .unwrap(),
            Some(receipt)
        );
        assert_eq!(ledger(&db, job).await, recorded);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_returns_return_the_parent_once() {
    let db = TestDb::new().await;
    returning_fixture(&db, returning_protocol("returning-intake", ROUTING_PARENT)).await;
    let repo = PgJobs::new(db.pool.clone());
    let (job, _, _, child) = returning_packet(&repo, true, 1).await;
    let stamp = stamp();
    let send = || repo.return_station_frame_at(&job, child.step_ids[1], &stamp);
    let (first, second, third) = tokio::join!(send(), send(), send());
    let first = first.unwrap();
    assert!(first.is_some());
    assert_eq!(second.unwrap(), first);
    assert_eq!(third.unwrap(), first);
    let frames = rebuilt(&db, job).await;
    assert_eq!(frames.len(), 4);
    assert_eq!(frames.iter().filter(|f| f.returned.is_some()).count(), 2);
}

/// Routes return one station after another: the enclosing station's own
/// `return` row applies to the parent's outcome in the same transaction.
#[tokio::test(flavor = "multi_thread")]
async fn a_return_route_above_a_return_route_returns_both() {
    let db = TestDb::new().await;
    returning_fixture(&db, returning_protocol("returning-intake", ROUTING_PARENT)).await;
    publish_routes(
        &db,
        ENCLOSING,
        2,
        json!([
            {"from": ROUTING_PARENT, "outcome": "tested", "to": "return", "as": "tested"},
            {"from": ROUTING_PARENT, "outcome": "failed", "to": "return", "as": "failed"},
            {"from": ABOVE_TARGET, "outcome": "done", "to": ROUTING_PARENT},
            {"from": ABOVE_TARGET, "outcome": "refused", "to": ROUTING_PARENT},
        ]),
    )
    .await;
    let repo = PgJobs::new(db.pool.clone());
    let (job, enclosing, _, child) = returning_packet(&repo, true, 1).await;
    repo.return_station_frame_at(&job, child.step_ids[1], &stamp())
        .await
        .unwrap()
        .unwrap();
    let frames = rebuilt(&db, job).await;
    assert_eq!(frames.len(), 3);
    assert!(frames.iter().all(|frame| frame.returned.is_some()));
    assert_eq!(
        step(&repo, enclosing.step_ids[1]).await.status,
        StepStatus::Completed
    );

    // The same road with the enclosing station's work unfinished: the
    // parent returns, and the wait above it is on the parent's terminal.
    let (job, enclosing, parent, child) = returning_packet(&repo, true, 1).await;
    let mut intake = step(&repo, enclosing.step_ids[0]).await;
    intake.status = StepStatus::Ready;
    sqlx::query("UPDATE steps SET status = 'ready' WHERE id = $1")
        .bind(*intake.id.inner().as_uuid())
        .execute(&db.pool)
        .await
        .unwrap();
    repo.return_station_frame_at(&job, child.step_ids[1], &stamp())
        .await
        .unwrap()
        .unwrap();
    let frames = rebuilt(&db, job).await;
    assert_eq!(
        frames
            .iter()
            .map(|f| f.returned.is_some())
            .collect::<Vec<_>>(),
        [false, true, true]
    );
    let held = &step(&repo, parent.step_ids[1]).await.metadata["held_for_parent_route"];
    assert_eq!(held["station"], ENCLOSING);
    assert!(held["missing"].to_string().contains("`intake`"), "{held}");
}

/// The route completes the parent's terminal only when nothing else is
/// asked for. Each case asks for one thing: the child returns, the
/// packet stands at the parent, no terminal is completed or skipped, the
/// station above is sent nothing, and the wait names what is missing.
#[tokio::test(flavor = "multi_thread")]
async fn a_return_route_never_supplies_what_the_parents_terminal_asks_for() {
    type Change = fn(&mut WorkflowSpec);
    let cases: [(&str, bool, Change, &str); 10] = [
        ("an unfinished working step", false, |_| {}, "`intake`"),
        (
            "a false ready_when",
            true,
            |spec| {
                spec.steps[1].ready_when =
                    "steps.intake.done AND job.metadata.approved = \"yes\"".into();
            },
            "ready_when",
        ),
        (
            "a missing field",
            true,
            |spec| {
                spec.steps[1].fields = vec![StepField {
                    required: true,
                    ..StepField::new("verdict", "string")
                }];
            },
            "`verdict`",
        ),
        (
            "a sign-off",
            true,
            |spec| spec.steps[1].sign_offs_required = vec!["platform-admin".into()],
            "sign-off",
        ),
        (
            "a presence ceremony",
            true,
            |spec| {
                spec.steps[1].assurance_required = Some(boss_core::job::Assurance::Presence);
                spec.steps[1].metadata_defaults =
                    json!({"outcome_kind": "completed", "plan": "return it"});
                spec.steps[1].fields = vec![StepField {
                    required: true,
                    ..StepField::new("plan", "string")
                }];
            },
            "assurance",
        ),
        (
            "an authority role",
            true,
            |spec| spec.steps[1].authority_role = Some("platform-admin".into()),
            "`platform-admin`",
        ),
        (
            "a person",
            true,
            |spec| {
                spec.steps[1].audience = Some(boss_jobs::audience::Audience::Individual(
                    "emp-david".into(),
                ));
            },
            "audience",
        ),
        (
            "work someone performs",
            true,
            |spec| {
                spec.steps[1].kind = "task".into();
                spec.steps[1].metadata_defaults = json!({});
            },
            "`task`",
        ),
        (
            "a packet field of the contract",
            true,
            |spec| {
                spec.steps[0].fields = vec![StepField {
                    required: true,
                    ..StepField::new("car", "string")
                }];
                spec.metadata["returns"]["outcomes"][0]["required_fields"] =
                    json!(["return_output.car"]);
                spec.metadata["packet_outputs"] = json!([
                    {"step": "intake", "field": "car", "packet_field": "return_output.car"}
                ]);
            },
            "return_output.car",
        ),
        (
            "a terminal its protocol does not have",
            true,
            |spec| {
                let mut second = spec.steps[1].clone();
                second.title = "tested-again".into();
                spec.steps.push(second);
            },
            "`tested-again`",
        ),
    ];
    for (what, worked, change, named) in cases {
        let db = TestDb::new().await;
        let mut protocol = returning_protocol("returning-intake", ROUTING_PARENT);
        change(&mut protocol);
        let published = returning_fixture(&db, protocol).await;
        let repo = PgJobs::new(db.pool.clone());
        let (job, _, parent, child) = returning_packet(&repo, worked, 1).await;
        let mut before = Vec::new();
        for id in &parent.step_ids {
            before.push(step(&repo, *id).await);
        }
        let stamp = stamp();
        let receipt = repo
            .return_station_frame_at(&job, child.step_ids[1], &stamp)
            .await
            .unwrap_or_else(|error| panic!("{what}: {error}"))
            .unwrap();

        let frames = rebuilt(&db, job).await;
        assert_eq!(
            frames
                .iter()
                .map(|f| f.returned.is_some())
                .collect::<Vec<_>>(),
            [false, false, true],
            "{what}"
        );
        for row in &before {
            assert_eq!(&step(&repo, row.id).await, row, "{what}");
        }
        let held = step(&repo, child.step_ids[1]).await.metadata["held_for_parent_route"].clone();
        assert!(
            held["missing"].to_string().contains(named),
            "{what}: {held}"
        );
        assert_eq!(held["station"], ROUTING_PARENT, "{what}");
        assert_eq!(held["frame"], json!(frames[1].id), "{what}");
        assert_eq!(held["returns_as"], "tested", "{what}");
        assert_eq!(held["publication"], json!(published), "{what}");
        assert_eq!(held["outcome"], "done", "{what}");

        let recorded = ledger(&db, job).await;
        assert_eq!(
            repo.return_station_frame_at(&job, child.step_ids[1], &stamp)
                .await
                .unwrap(),
            Some(receipt),
            "{what}"
        );
        assert_eq!(ledger(&db, job).await, recorded, "{what}");
    }
}

/// What a held packet waited for is done at the ordinary step door, and
/// the ordinary pop follows: the station above routes the outcome, and
/// the wait leaves the record with the frame it named.
#[tokio::test(flavor = "multi_thread")]
async fn a_held_return_finishes_at_the_ordinary_step_door() {
    let db = TestDb::new().await;
    returning_fixture(&db, returning_protocol("returning-intake", ROUTING_PARENT)).await;
    let repo = PgJobs::new(db.pool.clone());
    let (job, _, parent, child) = returning_packet(&repo, false, 1).await;
    repo.return_station_frame_at(&job, child.step_ids[1], &stamp())
        .await
        .unwrap()
        .unwrap();
    let wait = step(&repo, child.step_ids[1]).await.metadata["held_for_parent_route"].clone();
    assert_eq!(wait["terminal"], "tested");

    let app = app(&db);
    for id in [parent.step_ids[0], parent.step_ids[1]] {
        let (status, body) = complete(&app, job, id).await;
        assert!((200..300).contains(&status), "{status} {body}");
    }
    let frames = rebuilt(&db, job).await;
    assert_eq!(frames.len(), 4);
    assert_eq!(
        frames[1].returned.as_ref().unwrap().returned.outcome,
        "tested"
    );
    assert_eq!(frames[3].admitted.station, ABOVE_TARGET);
    assert!(
        step(&repo, child.step_ids[1])
            .await
            .metadata
            .get("held_for_parent_route")
            .is_none(),
        "the wait ends with the frame it named"
    );
}

/// A terminal can be completed at the step door while the child is still
/// open (its pop is refused then). The route pops the parent through the
/// one it names, and is held by any other.
#[tokio::test(flavor = "multi_thread")]
async fn a_return_route_reads_a_terminal_already_completed() {
    let db = TestDb::new().await;
    returning_fixture(&db, returning_protocol("returning-intake", ROUTING_PARENT)).await;
    let repo = PgJobs::new(db.pool.clone());
    for (completed, returns) in [(1, true), (2, false)] {
        let (job, _, parent, child) = returning_packet(&repo, true, 1).await;
        complete_row(&repo, parent.step_ids[completed]).await;
        repo.return_station_frame_at(&job, child.step_ids[1], &stamp())
            .await
            .unwrap()
            .unwrap();
        let frames = rebuilt(&db, job).await;
        assert_eq!(frames[1].returned.is_some(), returns);
        let held = step(&repo, child.step_ids[1]).await.metadata["held_for_parent_route"].clone();
        if returns {
            assert!(held.is_null(), "{held}");
        } else {
            assert!(held["missing"].to_string().contains("`failed`"), "{held}");
        }
    }
}

/// A protocol whose first step hands its packet to `station`.
fn handing_to(mut protocol: WorkflowSpec, station: &str) -> WorkflowSpec {
    protocol.steps[0].kind = boss_jobs::station_frames::AT_STATION.into();
    protocol.steps[0].metadata_defaults = json!({"station": station});
    protocol
}

async fn handed_off(repo: &PgJobs, job: JobId, step: StepId) -> FramePushed {
    match repo.hand_off_to_station_at(&job, step, &stamp()).await {
        Ok(boss_jobs::station_frames::HandOff::Admitted(frame)) => frame,
        other => panic!("the station must admit the hand-off: {other:?}"),
    }
}

/// A PACKET IS HELD ONLY WHERE IT WOULD END UP IN TWO PLACES (5ecfe669).
/// The parent's hand-off resumes on this return and the parent's route
/// claims it too. A hand-off that would start another step of the parent
/// holds the return: nothing is popped, admitted, resumed or output, the
/// child's outcome stays, and its terminal says why. One that starts
/// nothing resumes, and the route carries the packet on, as the published
/// change line does.
#[tokio::test(flavor = "multi_thread")]
async fn a_return_is_held_only_when_its_hand_off_starts_other_work() {
    // The parent's terminals wait for a mark the packet does not carry.
    fn quiet(spec: &mut WorkflowSpec) {
        for terminal in &mut spec.steps[1..] {
            terminal.ready_when = "steps.intake.done AND job.metadata.marked = \"yes\"".into();
        }
    }
    fn follows(spec: &mut WorkflowSpec) {
        for terminal in &mut spec.steps[1..] {
            terminal.ready_when = "steps.follow.done".into();
        }
        spec.steps.push(StepSpec {
            title: "follow".into(),
            kind: "task".into(),
            ready_when: "steps.intake.done".into(),
            ..Default::default()
        });
    }
    type Change = fn(&mut WorkflowSpec);
    const ENDS: &str = "a route up, the outcome it names";
    // Only the ending the route up names (`tested`) can open.
    fn only_its_own(spec: &mut WorkflowSpec) {
        quiet(spec);
        spec.steps[1].ready_when = "steps.intake.done".into();
    }
    // The route takes no ending that asks for someone, nor one of two.
    fn asks_for_a_sign_off(spec: &mut WorkflowSpec) {
        only_its_own(spec);
        spec.steps[1].sign_offs_required = vec!["platform-admin".into()];
    }
    fn twice(spec: &mut WorkflowSpec) {
        only_its_own(spec);
        let mut second = spec.steps[1].clone();
        second.title = "tested-again".into();
        spec.steps.push(second);
    }
    let cases: [(&str, bool, Change, &[&str]); 10] = [
        ("a route on, other work", true, follows, &["`follow`"]),
        (
            "a route on, the parent's outcomes",
            true,
            |_| {},
            &["`tested`", "`failed`"],
        ),
        ("a route on, nothing", true, quiet, &[]),
        ("a route up, other work", false, follows, &["`follow`"]),
        (
            "a route up, another of the parent's outcomes",
            false,
            |_| {},
            &["`failed`"],
        ),
        (
            "a route on, the outcome a route up would name",
            true,
            only_its_own,
            &["`tested`"],
        ),
        (ENDS, false, only_its_own, &[]),
        (
            "a route up, an outcome that needs a sign-off",
            false,
            asks_for_a_sign_off,
            &["`tested`"],
        ),
        (
            "a route up, two endings of that outcome",
            false,
            twice,
            &["`tested`", "`tested-again`"],
        ),
        ("a route up, nothing", false, quiet, &[]),
    ];
    for (what, to_child, change, started) in cases {
        let db = TestDb::new().await;
        let mut parent_protocol = handing_to(
            returning_protocol("returning-intake", ROUTING_PARENT),
            STATION,
        );
        change(&mut parent_protocol);
        let mut child_protocol = workflow(Some("return_output.verdict"));
        child_protocol.steps[1].fields.push(StepField {
            required: true,
            ..StepField::new("verdict", "string")
        });
        child_protocol.metadata["packet_outputs"] = json!([
            {"step": "finish", "field": "verdict", "packet_field": "return_output.verdict"}
        ]);
        let enclosing = returning_protocol("enclosing-intake", ENCLOSING);
        returning_fixture_of(&db, enclosing, parent_protocol, child_protocol).await;
        if to_child {
            publish_routes(
                &db,
                ROUTING_PARENT,
                2,
                json!([
                    {"from": STATION, "outcome": "done", "to": STATION},
                    {"from": STATION, "outcome": "refused", "to": STATION},
                ]),
            )
            .await;
        }
        let repo = PgJobs::new(db.pool.clone());
        let (job, _) = packet(&repo).await;
        let mut parent = None;
        for station in [ENCLOSING, ROUTING_PARENT] {
            parent = repo
                .admit_station_frame_at(&job, station, Uuid::new_v4(), &stamp())
                .await
                .unwrap();
        }
        let hand_off = parent.unwrap().step_ids[0];
        let child = handed_off(&repo, job, hand_off).await;
        let [inspect, terminal, not_taken] = child.step_ids[..] else {
            panic!("three admitted steps: {:?}", child.step_ids)
        };
        complete_row(&repo, inspect).await;
        let mut finish = step(&repo, terminal).await;
        finish.status = StepStatus::Completed;
        finish.metadata = json!({"verdict": "accepted"});
        repo.update_step(&finish).await.unwrap();

        let before = ledger(&db, job).await;
        let answer = repo.return_station_frame_at(&job, terminal, &stamp()).await;
        let returned: Vec<bool> = rebuilt(&db, job)
            .await
            .iter()
            .map(|frame| frame.returned.is_some())
            .collect();
        let output =
            repo.get_job(&job).await.unwrap().unwrap().metadata["return_output.verdict"].clone();
        let ended = step(&repo, terminal).await;
        let held = ended.metadata["held_for_return"].clone();
        assert_eq!(ended.status, StepStatus::Completed, "{what}");
        assert_eq!(ended.metadata["verdict"], "accepted", "{what}");

        if started.is_empty() {
            assert_eq!(answer.expect(what).unwrap().outcome, "done", "{what}");
            // Enclosing, parent and child, and the child again where it is
            // routed to. A route up waits on the parent's own terminal,
            // that the return itself can ready; then the parent returns, and
            // the enclosing station's own route sends the packet on.
            let ends = what == ENDS;
            let stack: &[bool] = match (to_child, ends) {
                (true, _) => &[false, false, true, false],
                (false, true) => &[false, true, true, false],
                (false, false) => &[false, false, true],
            };
            assert_eq!(returned, stack, "{what}");
            let waits = ended.metadata["held_for_parent_route"]["missing"].to_string();
            assert_eq!(
                waits.contains("ready_when"),
                !to_child && !ends,
                "{what}: {waits}"
            );
            assert_eq!(step(&repo, hand_off).await.status, StepStatus::Completed);
            assert_eq!(output, "accepted", "{what}");
            assert_eq!(held, Value::Null, "{what}");
            continue;
        }

        let refused = answer.expect_err(what).to_string();
        let why = held["why"]
            .as_str()
            .unwrap_or_else(|| panic!("{what}: {held}"));
        assert!(refused.contains(why), "{what}: {refused}");
        for named in started
            .iter()
            .copied()
            .chain([ROUTING_PARENT, "two places"])
        {
            assert!(why.contains(named), "{what}: {why}");
        }
        assert!(why.contains(&hand_off.to_string()), "{what}: {why}");
        assert_eq!(held["station"], STATION, "{what}");
        assert_eq!(held["outcome"], "done", "{what}");
        assert_eq!(returned, [false, false, false], "{what}");
        assert_eq!(output, Value::Null, "{what}: no output is left behind");
        assert_eq!(step(&repo, hand_off).await.status, StepStatus::Active);
        assert_eq!(step(&repo, not_taken).await.status, StepStatus::Pending);

        // The reason is the one write, and a re-send repeats neither it
        // nor the refusal's instant.
        let recorded = ledger(&db, job).await;
        assert_eq!(recorded.len(), before.len() + 1, "{what}");
        let (_, _, kind, payload) = recorded.last().unwrap();
        assert_eq!(kind, STEP_UPDATED, "{what}");
        assert_eq!(payload["metadata"]["held_for_return"], held, "{what}");
        repo.return_station_frame_at(&job, terminal, &stamp())
            .await
            .expect_err(what);
        assert_eq!(ledger(&db, job).await, recorded, "{what}");

        // The step door gives the same answer.
        let app = app(&db);
        let (status, body) = complete(&app, job, terminal).await;
        assert_eq!(status, 409, "{what}: {body}");
        assert!(body.contains("two places"), "{what}: {body}");
        assert_eq!(held_for_return(&app, job, terminal).await, held, "{what}");
    }
}

/// Wait until some backend is blocked by the one `holder` runs on.
async fn someone_waits_on(db: &TestDb, holder: i32) {
    for _ in 0..1_000 {
        let waits: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
             WHERE datname = current_database() AND $1 = ANY(pg_blocking_pids(pid)))",
        )
        .bind(holder)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        if waits {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("nobody came to wait on backend {holder}");
}

/// Complete `terminal` through the step door while another writer sets the
/// packet's `marked`: the door has read the packet as it was, and the edit
/// commits before the door's own write and the return it leads to.
async fn complete_while_marked(
    db: &TestDb,
    job: JobId,
    terminal: StepId,
    marked: &str,
) -> (u16, String) {
    let mut edits = db.pool.begin().await.unwrap();
    let editor: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *edits)
        .await
        .unwrap();
    sqlx::query("UPDATE jobs SET metadata = metadata || $2 WHERE id = $1")
        .bind(*job.inner().as_uuid())
        .bind(json!({"marked": marked}))
        .execute(&mut *edits)
        .await
        .unwrap();
    let door = tokio::spawn({
        let app = app(db);
        async move { complete(&app, job, terminal).await }
    });
    someone_waits_on(db, editor).await;
    edits.commit().await.unwrap();
    door.await.unwrap()
}

/// THE ROUTE AND THE PARENT'S READINESS ARE JUDGED FROM ONE READ (backlog
/// e5c22ea7). The parent's terminals wait on a mark the packet carries, and
/// the mark changes after the door read the packet and before the return is
/// judged. The return judged the packet as it stood and the readiness pass
/// after it judged the door's older copy, so a change was routed on to the
/// next station while its parent's terminals opened too: the two places
/// 5ecfe669 holds a return to prevent.
#[tokio::test(flavor = "multi_thread")]
async fn a_packet_that_moves_before_its_return_is_never_in_two_places() {
    let mut stood = Vec::new();
    for (read, now) in [("yes", "no"), ("no", "yes")] {
        let db = TestDb::new().await;
        let mut parent_protocol = handing_to(
            returning_protocol("returning-intake", ROUTING_PARENT),
            STATION,
        );
        for terminal in &mut parent_protocol.steps[1..] {
            terminal.ready_when = "steps.intake.done AND job.metadata.marked = \"yes\"".into();
        }
        returning_fixture(&db, parent_protocol).await;
        publish_routes(
            &db,
            ROUTING_PARENT,
            2,
            json!([
                {"from": STATION, "outcome": "done", "to": STATION},
                {"from": STATION, "outcome": "refused", "to": STATION},
            ]),
        )
        .await;
        let repo = PgJobs::new(db.pool.clone());
        let (job, _) = packet(&repo).await;
        let mark = json!({"marked": read}).as_object().cloned().unwrap();
        repo.merge_job_metadata_at(&job, &mark, None, &stamp())
            .await
            .unwrap();
        let parent = repo
            .admit_station_frame_at(&job, ROUTING_PARENT, Uuid::new_v4(), &stamp())
            .await
            .unwrap()
            .unwrap();
        let child = handed_off(&repo, job, parent.step_ids[0]).await;
        complete_row(&repo, child.step_ids[0]).await;
        let (status, body) = complete_while_marked(&db, job, child.step_ids[1], now).await;
        assert_eq!((200..300).contains(&status), now == "no", "{status} {body}");

        let returned: Vec<bool> = rebuilt(&db, job)
            .await
            .iter()
            .map(|frame| frame.returned.is_some())
            .collect();
        let mut parents = Vec::new();
        for id in &parent.step_ids {
            parents.push(step(&repo, *id).await.status);
        }
        stood.push((now, returned, parents));
    }
    use StepStatus::{Active, Completed, Pending};
    assert_eq!(
        stood,
        [
            // Routed on, so nothing of the parent's starts.
            (
                "no",
                vec![false, true, false],
                vec![Completed, Pending, Pending]
            ),
            // Held, so nothing is routed or started.
            ("yes", vec![false, false], vec![Active, Pending, Pending]),
        ]
    );
}

/// The other half of the one read: with no route to claim the return, the
/// steps the resumed hand-off opens are opened by the return itself, with
/// the events and the ready stamp any promotion leaves. A step whose
/// condition the packet does not meet stays as it was, and the readiness
/// pass that follows at the door finds nothing left to move.
#[tokio::test(flavor = "multi_thread")]
async fn a_return_opens_what_its_hand_off_started_in_the_same_transaction() {
    let db = TestDb::new().await;
    let mut outer = handing_to(workflow(None), ROUTING_TARGET);
    outer.steps[2].ready_when = "steps.inspect.done AND job.metadata.marked = \"yes\"".into();
    station_with(&db, outer).await;
    let mut inner = workflow(None);
    inner.kind = TARGET_WORKFLOW.into();
    inner.metadata["owner"] = json!(ROUTING_TARGET);
    PgWorkflows::for_fixture(db.pool.clone())
        .bootstrap_reconcile(&[inner], stamp().actor(), stamp().timestamp)
        .await
        .unwrap();
    publish_admission_station(
        &db,
        ROUTING_TARGET,
        ROUTING_TARGET,
        TARGET_WORKFLOW,
        Some(STATION),
    )
    .await;
    let repo = PgJobs::new(db.pool.clone());
    let (job, _) = packet(&repo).await;
    let (_, outer) = admit(&repo, job).await;
    let inner = handed_off(&repo, job, outer.step_ids[0]).await;
    complete_row(&repo, inner.step_ids[0]).await;
    complete_row(&repo, inner.step_ids[1]).await;

    let at = stamp();
    repo.return_station_frame_at(&job, inner.step_ids[1], &at)
        .await
        .unwrap()
        .expect("the inner frame returns");
    let opened = async || {
        let mut read = Vec::new();
        for id in &outer.step_ids[1..] {
            read.push(step(&repo, *id).await.status);
        }
        read
    };
    let stands = [StepStatus::Ready, StepStatus::Pending];
    assert_eq!(opened().await, stands);
    let finish = outer.step_ids[1];
    let since: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT became_ready_at FROM steps WHERE id = $1")
            .bind(*finish.inner().as_uuid())
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(
        since.map(|since| since.timestamp_micros()),
        Some(at.timestamp.timestamp_micros())
    );
    let said = async || -> Vec<(String, String)> {
        sqlx::query_as(
            "SELECT kind, payload->>'status' FROM event_outbox
              WHERE COALESCE(payload->>'step_id', payload->>'id') = $1
                AND kind IN ('jobs.step.updated', 'step.ready.task') ORDER BY id",
        )
        .bind(finish.to_string())
        .fetch_all(&db.pool)
        .await
        .map(|rows: Vec<(String, Option<String>)>| {
            rows.into_iter()
                .map(|(kind, status)| (kind, status.unwrap_or_default()))
                .collect()
        })
        .unwrap()
    };
    let recorded = said().await;
    assert_eq!(
        recorded,
        [
            ("jobs.step.updated".to_owned(), "ready".to_owned()),
            ("step.ready.task".to_owned(), String::new()),
        ]
    );

    // The same request again reads the recorded return and opens nothing.
    let (status, body) = complete(&app(&db), job, inner.step_ids[1]).await;
    assert!((200..300).contains(&status), "{status} {body}");
    assert_eq!(opened().await, stands);
    assert_eq!(said().await, recorded);
}

/// The same hold one station up: the child returns, its parent's own
/// return would be in two places, and the packet stands at the parent
/// with that reason on the child's terminal.
#[tokio::test(flavor = "multi_thread")]
async fn a_parent_whose_own_return_would_land_in_two_places_stands_with_the_reason() {
    let db = TestDb::new().await;
    returning_fixture_of(
        &db,
        handing_to(
            returning_protocol("enclosing-intake", ENCLOSING),
            ROUTING_PARENT,
        ),
        returning_protocol("returning-intake", ROUTING_PARENT),
        workflow(None),
    )
    .await;
    let repo = PgJobs::new(db.pool.clone());
    let (job, _) = packet(&repo).await;
    let enclosing = repo
        .admit_station_frame_at(&job, ENCLOSING, Uuid::new_v4(), &stamp())
        .await
        .unwrap()
        .unwrap();
    let hand_off = enclosing.step_ids[0];
    let parent = handed_off(&repo, job, hand_off).await;
    complete_row(&repo, parent.step_ids[0]).await;
    let (_, child) = admit(&repo, job).await;
    complete_row(&repo, child.step_ids[0]).await;
    complete_row(&repo, child.step_ids[1]).await;
    repo.return_station_frame_at(&job, child.step_ids[1], &stamp())
        .await
        .unwrap()
        .expect("the child itself returns");

    let returned: Vec<bool> = rebuilt(&db, job)
        .await
        .iter()
        .map(|frame| frame.returned.is_some())
        .collect();
    assert_eq!(returned, [false, false, true]);
    assert_eq!(step(&repo, hand_off).await.status, StepStatus::Active);
    let held = step(&repo, child.step_ids[1]).await.metadata["held_for_parent_route"].clone();
    assert_eq!(held["station"], ROUTING_PARENT, "{held}");
    let missing = held["missing"].to_string();
    assert!(
        missing.contains("two places") && missing.contains(&hand_off.to_string()),
        "{held}"
    );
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

#[tokio::test(flavor = "multi_thread")]
async fn a_parent_return_copies_the_nested_handoffs_evidence() {
    use boss_jobs::station_frames::{AT_STATION, HandOff};

    let db = TestDb::new().await;
    let mut outer = workflow(None);
    outer.metadata["returns"]["outcomes"][0]["required_fields"] = json!([
        "return_output.outcome",
        "return_output.frame",
        "return_output.timestamp"
    ]);
    outer.steps[0].kind = AT_STATION.into();
    outer.steps[0].metadata_defaults = json!({"station": ROUTING_TARGET});
    outer.steps[0].fields = [
        ("returned", "string"),
        ("frame_id", "non-empty-string"),
        ("returned_at", "date-time"),
    ]
    .into_iter()
    .map(|(name, field_type)| StepField {
        required: true,
        ..StepField::new(name, field_type)
    })
    .collect();
    outer.metadata["packet_outputs"] = json!([
        {"step": "inspect", "field": "returned", "packet_field": "return_output.outcome"},
        {"step": "inspect", "field": "frame_id", "packet_field": "return_output.frame"},
        {"step": "inspect", "field": "returned_at", "packet_field": "return_output.timestamp"}
    ]);
    station_with(&db, outer).await;

    let mut inner = workflow(None);
    inner.kind = TARGET_WORKFLOW.into();
    inner.metadata["owner"] = json!(ROUTING_TARGET);
    let stamp = stamp();
    PgWorkflows::for_fixture(db.pool.clone())
        .bootstrap_reconcile(&[inner], stamp.actor(), stamp.timestamp)
        .await
        .unwrap();
    publish_admission_station(
        &db,
        ROUTING_TARGET,
        ROUTING_TARGET,
        TARGET_WORKFLOW,
        Some(STATION),
    )
    .await;

    let repo = PgJobs::new(db.pool.clone());
    let (job, _) = packet(&repo).await;
    let (_, outer) = admit(&repo, job).await;
    let HandOff::Admitted(inner) = repo
        .hand_off_to_station_at(&job, outer.step_ids[0], &stamp)
        .await
        .unwrap()
    else {
        panic!("the nested station must admit the hand-off");
    };
    complete_row(&repo, inner.step_ids[0]).await;
    complete_row(&repo, inner.step_ids[1]).await;
    let returned = repo
        .return_station_frame_at(&job, inner.step_ids[1], &stamp)
        .await
        .unwrap()
        .unwrap();

    let handoff = step(&repo, outer.step_ids[0]).await;
    assert_eq!(handoff.status, StepStatus::Completed);
    assert_eq!(handoff.metadata["returned"], "done");
    complete_row(&repo, outer.step_ids[1]).await;
    repo.return_station_frame_at(&job, outer.step_ids[1], &stamp)
        .await
        .unwrap()
        .unwrap();
    let packet = repo.get_job(&job).await.unwrap().unwrap();
    assert_eq!(packet.metadata["return_output.outcome"], "done");
    assert_eq!(
        packet.metadata["return_output.frame"],
        returned.frame_id.to_string()
    );
    assert_eq!(
        packet.metadata["return_output.timestamp"],
        stamp.timestamp.to_rfc3339()
    );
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
