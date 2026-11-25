//! A sign-off lands only on a step of the packet its path names.
//!
//! THE DEFECT (backlog 3669f62f, the landed review of car 02218482,
//! reviewer run ed871ea0). `POST /api/jobs/{id}/steps/{step_id}/sign-offs`
//! resolved the path's job id, then read the step by its OWN id and ran
//! the role and policy checks, and never compared `step.job_id` to the
//! job it had resolved. So a sign-off POSTed under packet A for packet
//! B's step answered 200, persisted a stamp on B's step, and recorded a
//! `jobs.step.signed_off` event whose `job_id` named A: an approval on
//! the wrong packet, and provenance that points at a packet the signer
//! never touched. The PATCH and PUT step doors have refused that with a
//! 404 all along ("step not on this job"); this door was the one
//! without it.
//!
//! The guard predates short ids — a full uuid of the wrong packet has
//! the same shape — and car 02218482 widened the reach to the eight
//! characters every surface prints, which is why both spellings are
//! asserted below.
//!
//! THE CONTROL is the same signer, the same grant and the same step,
//! addressed through the packet that owns it: it must sign, and record
//! exactly one event naming that packet. Without it, the refusals above
//! would pass against a door that had merely stopped signing anything.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepId, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::events::STEP_SIGNED_OFF;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::step_registry::StepRegistry;
use boss_jobs::{InMemoryJobs, JobsRepository};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use chrono::NaiveDate;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const ROLE: &str = "platform-admin";
/// Packet A — the one the path names. Controlled ids so the eight
/// character prefix is unique and deterministic.
const PACKET_A: &str = "a1a1a1a1-1111-4111-8111-111111111111";
/// Packet B — the one that owns the step.
const PACKET_B: &str = "b2b2b2b2-2222-4222-8222-222222222222";
/// B's sign-off step.
const B_STEP: &str = "c3c3c3c3-3333-4333-8333-333333333333";

fn admin_header() -> String {
    json!({
        "id": "emp-op",
        "role": ROLE,
        "access_tier": "operator",
        "territory_account_ids": [],
        "direct_report_ids": [],
        "department": "platform",
    })
    .to_string()
}

fn packet(id: &str, title: &str) -> Job {
    Job {
        id: JobId::from_uuid(Uuid::parse_str(id).unwrap()),
        status: JobStatus::Open,
        metadata: json!({}),
        ..Job::new(
            "backlog-item",
            Subject::new("custom", "bosspipeline"),
            title,
            "emp-op",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 11, 24).unwrap(),
        )
    }
}

/// Two open packets; B carries one ready sign-off step that requires
/// `platform-admin`, and the signer holds every grant the door asks
/// for — so nothing but containment can refuse the wrong-packet write.
async fn seed() -> (Router, Arc<InMemoryJobs>, Arc<RecordingEventBus>) {
    let jobs = Arc::new(InMemoryJobs::new());
    jobs.create_job(&packet(PACKET_A, "the packet the path names"))
        .await
        .unwrap();
    jobs.create_job(&packet(PACKET_B, "the packet that owns the step"))
        .await
        .unwrap();
    let step = Step {
        id: StepId::from_uuid(Uuid::parse_str(B_STEP).unwrap()),
        spec_slug: Some("approve".into()),
        status: StepStatus::Ready,
        metadata: json!({ "authority_role": ROLE }),
        ..Step::new(
            JobId::from_uuid(Uuid::parse_str(PACKET_B).unwrap()),
            "sign-off",
            "Approve the change",
            0,
        )
    }
    .with_sign_offs_required(vec![ROLE.into()]);
    jobs.add_step(&step).await.unwrap();

    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow(ROLE, Action::Read, Resource::job(), Scope::All)
            .allow(ROLE, Action::Update, Resource::step(), Scope::All)
            .allow(
                ROLE,
                Action::SignOff,
                Resource::new(format!("step-signoff:{ROLE}")),
                Scope::All,
            )
            .build(),
    );
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let state = JobsApiState {
        step_registry: Arc::new(StepRegistry::v1()),
        ..JobsApiState::minimal(
            jobs.clone(),
            bus.clone(),
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    };
    (router(state), jobs, bus)
}

async fn sign_off(app: &Router, job_segment: &str) -> (StatusCode, Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/jobs/{job_segment}/steps/{B_STEP}/sign-offs"))
                .header("content-type", "application/json")
                .header("x-boss-user", admin_header())
                .body(Body::from(json!({ "role": ROLE }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, body)
}

async fn b_step(jobs: &InMemoryJobs) -> Step {
    jobs.get_step(&StepId::from_uuid(Uuid::parse_str(B_STEP).unwrap()))
        .await
        .unwrap()
        .expect("B's step is there")
}

/// Every signed-off marker the door left, wherever it went: the outbox
/// the append writes through, and the bus. One event seen in both is
/// counted once, by its id.
fn signed_off_events(jobs: &InMemoryJobs, bus: &RecordingEventBus) -> Vec<Value> {
    let mut seen = std::collections::BTreeSet::new();
    jobs.recorded_events()
        .into_iter()
        .chain(bus.events())
        .filter(|e| e.kind == STEP_SIGNED_OFF && seen.insert(e.id.to_string()))
        .map(|e| e.payload)
        .collect()
}

/// THE BUG: packet A's id — full, and the eight characters a surface
/// prints — must not reach packet B's step. 404, no stamp on B's step,
/// no signed-off event anywhere.
#[tokio::test]
async fn a_sign_off_under_another_packets_id_is_not_found_and_writes_nothing() {
    let (app, jobs, bus) = seed().await;
    let recorded_before = jobs.recorded_events().len();

    for job_segment in [PACKET_A, &PACKET_A[..8]] {
        let (status, body) = sign_off(&app, job_segment).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "a step of {PACKET_B} is not a step of {job_segment}: {body}"
        );
        let step = b_step(&jobs).await;
        assert!(
            step.sign_offs.is_empty(),
            "nothing may be stamped on B's step through {job_segment}: {:?}",
            step.sign_offs
        );
        assert!(
            signed_off_events(&jobs, &bus).is_empty(),
            "no {STEP_SIGNED_OFF} may be recorded or published through {job_segment}"
        );
        assert_eq!(
            jobs.recorded_events().len(),
            recorded_before,
            "a refused sign-off records no event at all through {job_segment}"
        );
    }
}

/// THE CONTROL: the same signer and grant, through the packet that owns
/// the step — full id and short — signs once, and the one event it
/// records names THAT packet.
#[tokio::test]
async fn the_owning_packets_id_still_signs_and_its_event_names_that_packet() {
    let (app, jobs, bus) = seed().await;

    let (status, body) = sign_off(&app, &PACKET_B[..8]).await;
    assert_eq!(status, StatusCode::OK, "the owning packet signs: {body}");
    let step = b_step(&jobs).await;
    assert_eq!(step.sign_offs.len(), 1, "{:?}", step.sign_offs);
    assert_eq!(step.sign_offs[0].role, ROLE);

    let events = signed_off_events(&jobs, &bus);
    assert_eq!(events.len(), 1, "exactly one signed-off event: {events:?}");
    assert_eq!(
        events[0]["job_id"], PACKET_B,
        "the event names the packet the step belongs to"
    );
    assert_eq!(events[0]["step_id"], B_STEP);

    // The full id is the same packet: idempotent, no second stamp.
    let (status, body) = sign_off(&app, PACKET_B).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(b_step(&jobs).await.sign_offs.len(), 1);
}
