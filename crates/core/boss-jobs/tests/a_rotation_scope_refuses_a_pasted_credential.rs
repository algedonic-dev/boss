//! A rotation's scope step refuses a credential pasted where its name
//! belongs (backlog e9e1bdcb), at every door that can write the field,
//! BEFORE anything is stored.
//!
//! `old_token` names the old token by its name or numeric id at the
//! issuer. It was a free string, so a pasted value stayed on the step and
//! in its events, and a completed step cannot be edited. The shapes are
//! `boss_jobs::credential_shape`'s and are tested there; this file holds
//! the doors: each refusal names the field, repeats no four characters of
//! what was typed in its answer, its recorded refusal or any event, and
//! leaves the packet as it was.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::job::{Job, JobStatus, Priority, Step, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::registry::{WorkflowRegistry, WorkflowSpec, WorkflowStatus, platform_bundle_path};
use boss_jobs::{InMemoryJobs, InMemoryWorkflows, JobsRepository};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use chrono::NaiveDate;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const KIND: &str = "credential-rotation";
const NAME: &str = "boss-dev-forge-token-1a2b3c4d";

/// The fixture of the broker's own no-echo tests (car 53ccea40), joined
/// here: synthetic, and no four characters of it can be met by chance in
/// an id, because none are all hex.
fn pasted() -> String {
    ["Wq8ZtRk5NvXj", "2HsLy9MpGu4T"].concat()
}

struct Stack {
    app: Router,
    jobs: Arc<InMemoryJobs>,
    kinds: Arc<InMemoryWorkflows>,
}

fn stack() -> Stack {
    let jobs = Arc::new(InMemoryJobs::new());
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    let mut policy = FakePolicyClient::builder();
    for (action, resource) in [
        (Action::Create, Resource::job()),
        (Action::Read, Resource::job()),
        (Action::Update, Resource::job()),
        (Action::Update, Resource::step()),
        (Action::Publish, Resource::workflow()),
    ] {
        policy = policy.allow("platform-admin", action, resource, Scope::All);
    }
    let policy: Arc<dyn PolicyClient> = Arc::new(policy.build());
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let registry: Arc<dyn WorkflowRegistry> = kinds.clone();
    let state = JobsApiState {
        kind_registry: Some(registry),
        ..JobsApiState::minimal(
            jobs.clone(),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    };
    Stack {
        app: router(state),
        jobs,
        kinds,
    }
}

impl Stack {
    async fn send(&self, method: &str, uri: &str, body: Value) -> (StatusCode, String) {
        let user = json!({
            "id": "emp-scoper",
            "role": "platform-admin",
            "access_tier": "operator",
            "territory_account_ids": [],
            "direct_report_ids": [],
            "department": "platform",
        });
        let answer = self
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("content-type", "application/json")
                    .header("x-boss-user", user.to_string())
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = answer.status();
        let bytes = answer.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    /// A packet of no registered protocol, so every door may be asked.
    async fn packet(&self) -> Job {
        let job = Job {
            status: JobStatus::Open,
            ..Job::new(
                "ad-hoc",
                Subject::new("custom", "synthetic-this-token"),
                "Rotate it",
                "emp-scoper",
                Priority::Standard,
                NaiveDate::from_ymd_opt(2026, 12, 13).unwrap(),
            )
        };
        self.jobs.create_job(&job).await.unwrap();
        job
    }

    async fn scope_step(&self, job: &Job, status: StepStatus, metadata: Value) -> Step {
        let mut step = Step::new(job.id, KIND, "Scope the rotation", 0);
        step.status = status;
        step.metadata = metadata;
        self.jobs.add_step(&step).await.unwrap();
        step
    }

    async fn stored(&self, step: &Step) -> Step {
        self.jobs.get_step(&step.id).await.unwrap().unwrap()
    }

    /// The refusal names the field and the reason; neither it, the row
    /// kept for it, nor any event repeats a fragment of what was typed.
    async fn assert_refused(&self, door: &str, (status, said): (StatusCode, String)) {
        let typed = pasted();
        assert!(status.is_client_error(), "{door}: {status} {said}");
        assert!(
            said.contains("old_token") && said.contains("looks like a credential value"),
            "{door}: the refusal names the field and the reason: {said}"
        );
        let rows = self.jobs.step_write_refusals(100).await.unwrap();
        let kept = serde_json::to_string(&rows).unwrap();
        let events = serde_json::to_string(&self.jobs.recorded_events()).unwrap();
        for (place, text) in [
            ("answer", &said),
            ("refusal row", &kept),
            ("event", &events),
        ] {
            let runs = boss_testing::credential_runs(&typed, text);
            assert!(runs.is_empty(), "{door}: the {place} repeats {runs:?}");
        }
    }
}

fn scoped(old_token: impl Into<Value>) -> Value {
    json!({"credential": "synthetic-this-token", "reason": "drill", "old_token": old_token.into()})
}

#[tokio::test]
async fn the_merge_door_refuses_it_and_stores_nothing() {
    let s = stack();
    let job = s.packet().await;
    let step = s
        .scope_step(&job, StepStatus::Ready, json!({"reason": "drill"}))
        .await;
    let uri = format!("/api/jobs/{}/steps/{}/metadata", job.id, step.id);
    for value in [
        json!(pasted()),
        json!(format!("the old one was {}", pasted())),
        json!({"value": pasted()}),
        json!([pasted()]),
    ] {
        let answer = s.send("PATCH", &uri, json!({"old_token": value})).await;
        s.assert_refused("merge", answer).await;
    }
    assert_eq!(s.stored(&step).await.metadata, json!({"reason": "drill"}));

    let (status, said) = s.send("PATCH", &uri, json!({"old_token": NAME})).await;
    assert!(status.is_success(), "a name is stored: {status} {said}");
    assert_eq!(s.stored(&step).await.metadata["old_token"], NAME);
}

#[tokio::test]
async fn the_conditional_completion_refuses_it_as_evidence() {
    let s = stack();
    let job = s.packet().await;
    let held = json!({"credential": "c", "reason": "r"});
    let step = s.scope_step(&job, StepStatus::Active, held.clone()).await;
    let uri = format!("/api/jobs/{}/steps/{}/complete-if", job.id, step.id);
    let completing = |value: &str| {
        json!({
            "operation_id": "7d1f0c7e-6a55-4b0e-9a53-0f6f5f0f7a10",
            "expected": {"status": "active", "assignee_id": null},
            "evidence": {"old_token": value},
        })
    };
    let answer = s.send("POST", &uri, completing(&pasted())).await;
    s.assert_refused("conditional completion", answer).await;
    let stored = s.stored(&step).await;
    assert_eq!((stored.status, stored.metadata), (StepStatus::Active, held));

    let (status, said) = s.send("POST", &uri, completing(NAME)).await;
    assert!(status.is_success(), "a name completes it: {status} {said}");
}

#[tokio::test]
async fn the_first_record_door_refuses_it() {
    let s = stack();
    let job = s.packet().await;
    let step = s.scope_step(&job, StepStatus::Ready, json!({})).await;
    let uri = format!("/api/jobs/{}/steps/{}/metadata/records", job.id, step.id);
    let record =
        |value: &str| json!({"key": "old_token", "value": value, "expected_absence": true});
    let answer = s.send("POST", &uri, record(&pasted())).await;
    s.assert_refused("first record", answer).await;
    assert_eq!(s.stored(&step).await.metadata, json!({}));

    let (status, said) = s.send("POST", &uri, record("4242")).await;
    assert!(status.is_success(), "an id is recorded: {status} {said}");
}

#[tokio::test]
async fn a_step_is_not_posted_holding_it_open_or_completed() {
    for status in [StepStatus::Ready, StepStatus::Completed] {
        let s = stack();
        let job = s.packet().await;
        let uri = format!("/api/jobs/{}/steps", job.id);
        let mut step = Step::new(job.id, KIND, "Scope the rotation", 0);
        step.status = status;
        step.metadata = scoped(pasted());
        let answer = s
            .send("POST", &uri, serde_json::to_value(&step).unwrap())
            .await;
        s.assert_refused("add step", answer).await;
        assert!(s.jobs.list_steps(&job.id).await.unwrap().is_empty());

        step.metadata = scoped(NAME);
        let (code, said) = s
            .send("POST", &uri, serde_json::to_value(&step).unwrap())
            .await;
        assert_eq!(code, StatusCode::CREATED, "a name is posted: {said}");
    }
}

/// A value stored before the check existed: the step is not completed
/// over it, and taking it out is the way on.
#[tokio::test]
async fn completion_refuses_a_value_already_on_the_step_until_it_is_removed() {
    let s = stack();
    let job = s.packet().await;
    let step = s
        .scope_step(&job, StepStatus::Active, scoped(pasted()))
        .await;
    let uri = format!("/api/jobs/{}/steps/{}", job.id, step.id);
    let answer = s.send("PUT", &uri, json!({"status": "completed"})).await;
    assert_eq!(answer.0, StatusCode::BAD_REQUEST);
    s.assert_refused("completion", answer).await;
    assert_eq!(s.stored(&step).await.status, StepStatus::Active);

    // The PUT writes no metadata, so it is no way round the merge door.
    let (status, said) = s
        .send(
            "PUT",
            &uri,
            json!({"status": "completed", "metadata": scoped(pasted())}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{said}");
    assert!(boss_testing::credential_runs(&pasted(), &said).is_empty());

    let merge = format!("{uri}/metadata");
    let (status, said) = s.send("PATCH", &merge, json!({"old_token": null})).await;
    assert!(status.is_success(), "{status} {said}");
    let (status, said) = s.send("PUT", &uri, json!({"status": "completed"})).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{said}");
}

/// The names real rotations use complete the step, and so does the eight
/// characters an older packet names the token by. Every field the kind
/// declares this of is asked, read off the registry, so the retiring one
/// is held for as long as it is declared and no longer.
#[tokio::test]
async fn a_name_an_id_and_eight_characters_still_complete_the_step() {
    let registry = boss_jobs::step_registry::StepRegistry::v1();
    let fields: Vec<&str> = registry
        .get(KIND)
        .unwrap()
        .fields
        .iter()
        .filter(|field| field.refuses.is_some())
        .map(|field| field.name)
        .collect();
    assert!(fields.contains(&"old_token"), "{fields:?}");
    let s = stack();
    for field in fields {
        for value in [
            NAME,
            "4242",
            "3f2a9c1e-8b7d-4c6a-9e5f-1a2b3c4d5e6f",
            "1b9ad2e6",
        ] {
            let job = s.packet().await;
            let metadata = json!({"credential": "c", "reason": "r", field: value});
            let step = s.scope_step(&job, StepStatus::Active, metadata).await;
            let uri = format!("/api/jobs/{}/steps/{}", job.id, step.id);
            let (status, said) = s.send("PUT", &uri, json!({"status": "completed"})).await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{field} {value}: {said}");
        }
        let job = s.packet().await;
        let step = s.scope_step(&job, StepStatus::Ready, json!({})).await;
        let uri = format!("/api/jobs/{}/steps/{}/metadata", job.id, step.id);
        let answer = s.send("PATCH", &uri, json!({field: pasted()})).await;
        s.assert_refused(field, answer).await;
    }
}

/// The check follows the step type's declaration, not the field's name.
#[tokio::test]
async fn another_kind_may_hold_a_field_of_the_same_name() {
    let s = stack();
    let job = s.packet().await;
    let mut step = Step::new(job.id, "task", "Something else", 0);
    step.status = StepStatus::Ready;
    s.jobs.add_step(&step).await.unwrap();
    let uri = format!("/api/jobs/{}/steps/{}/metadata", job.id, step.id);
    let (status, said) = s.send("PATCH", &uri, json!({"old_token": pasted()})).await;
    assert!(status.is_success(), "{status} {said}");
}

/// A correction quotes the field, so it is a second copy waiting to be
/// made: none is taken that carries a value, or beside a field that does.
#[tokio::test]
async fn a_correction_is_not_a_way_to_write_it() {
    let s = stack();
    let job = s.packet().await;
    let named = s
        .scope_step(&job, StepStatus::Completed, scoped(NAME))
        .await;
    let held = s
        .scope_step(&job, StepStatus::Completed, scoped(pasted()))
        .await;
    let uri = |step: &Step| format!("/api/jobs/{}/steps/{}/corrections", job.id, step.id);
    let correction = |reads: &str, should: &str, why: &str| json!({"field": "old_token", "reads": reads, "should_read": should, "why": why});
    let typed = pasted();
    for (step, body) in [
        (&named, correction(NAME, &typed, "wrong one")),
        (
            &named,
            correction(NAME, "boss-gcp", &format!("not {typed}")),
        ),
        (&held, correction(&typed, NAME, "a value was pasted")),
        (&held, correction(&typed[..6], NAME, "a value was pasted")),
    ] {
        let answer = s.send("POST", &uri(step), body).await;
        s.assert_refused("correction", answer).await;
    }
    let (status, said) = s
        .send("POST", &uri(&named), correction(NAME, "boss-gcp", "typo"))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{said}");
}

/// What a person signed stays what they signed (design aa8eea32): the
/// credential broker revokes the token a completed scope step names, so no
/// door writes that step's fields again, and the packet takes no second
/// scope step. Each is asked to change, remove and add one; a job-metadata
/// key of the same name lands on the packet and not on the step.
#[tokio::test]
async fn a_completed_scope_keeps_the_token_it_named_at_every_door() {
    let s = stack();
    s.kinds.seed(copying_spec(1, false)).unwrap();
    let job = Job {
        status: JobStatus::Open,
        ..Job::new(
            "rotate-a-credential",
            Subject::new("custom", "c"),
            "Rotate it",
            "emp-scoper",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 12, 14).unwrap(),
        )
    };
    s.jobs.create_job(&job).await.unwrap();
    let signed = json!({
        "credential": "c", "reason": "r", "human_only": true,
        "old_token": NAME, "old_token_id": "17",
    });
    let step = s
        .scope_step(&job, StepStatus::Completed, signed.clone())
        .await;
    let packet = format!("/api/jobs/{}", job.id);
    let uri = format!("{packet}/steps/{}", step.id);
    let mut forged = signed.clone();
    forged["old_token_id"] = json!("18");
    for (method, door, body) in [
        ("PATCH", "/metadata", json!({"old_token_id": "18"})),
        ("PATCH", "/metadata", json!({"old_token_id": null})),
        ("PATCH", "/metadata", json!({"old_token": "boss-gcp"})),
        ("PATCH", "/metadata", json!({"human_only": false})),
        (
            "PUT",
            "",
            json!({"status": "completed", "metadata": forged.clone()}),
        ),
        ("PUT", "", json!({"status": "active"})),
        (
            "POST",
            "/metadata/records",
            json!({"key": "old_token_id", "value": "18", "expected_absence": true}),
        ),
        (
            "POST",
            "/complete-if",
            json!({
                "operation_id": "7d1f0c7e-6a55-4b0e-9a53-0f6f5f0f7a10",
                "expected": {"status": "completed", "assignee_id": null},
                "evidence": {"old_token_id": "18"},
            }),
        ),
    ] {
        let (status, said) = s.send(method, &format!("{uri}{door}"), body.clone()).await;
        assert!(
            status.is_client_error(),
            "{method} {door} {body}: {status} {said}"
        );
        let stored = s.stored(&step).await;
        assert_eq!(
            (stored.status, stored.metadata),
            (StepStatus::Completed, signed.clone()),
            "{method} {door} {body}"
        );
    }

    let mut second = Step::new(job.id, KIND, "Scope the rotation", 1);
    second.spec_slug = Some("scope".into());
    second.status = StepStatus::Ready;
    second.metadata = forged;
    let body = serde_json::to_value(&second).unwrap();
    let (status, said) = s.send("POST", &format!("{packet}/steps"), body).await;
    assert_eq!(status, StatusCode::CONFLICT, "{said}");
    assert_eq!(s.jobs.list_steps(&job.id).await.unwrap().len(), 1);

    let (status, said) = s
        .send(
            "PATCH",
            &format!("{packet}/metadata"),
            json!({"old_token_id": "18"}),
        )
        .await;
    assert!(status.is_success(), "{status} {said}");
    assert_eq!(s.stored(&step).await.metadata, signed);
}

/// A protocol whose scope step copies the packet's own `old_token`, the
/// one way admission or a move could put a value on the step.
fn copying_spec(version: i32, copies: bool) -> WorkflowSpec {
    let mut spec = boss_jobs::seed_loader::load_workflows(platform_bundle_path())
        .expect("the platform bundle parses")
        .into_iter()
        .find(|w| w.kind == "rotate-a-credential")
        .expect("the bundle ships rotate-a-credential");
    spec.version = version;
    spec.status = WorkflowStatus::Active;
    if copies {
        let scope = spec
            .steps
            .iter_mut()
            .find(|step| step.title == "scope")
            .unwrap();
        scope.metadata_defaults["old_token"] = json!("{metadata.old_token}");
    }
    spec
}

fn rotation(old_token: &str) -> Value {
    json!({
        "kind": "rotate-a-credential",
        "status": "open",
        "title": "Rotate it",
        "owner_id": "emp-scoper",
        "priority": "standard",
        "opened_on": "2026-12-13",
        "tags": [],
        "subject": {"subject_kind": "custom", "id": "synthetic-this-token"},
        "metadata": {"old_token": old_token},
    })
}

#[tokio::test]
async fn admission_refuses_a_protocol_that_would_copy_it_onto_the_step() {
    let s = stack();
    s.kinds.seed(copying_spec(1, true)).unwrap();
    let answer = s.send("POST", "/api/jobs", rotation(&pasted())).await;
    s.assert_refused("admission", answer).await;
    assert!(s.jobs.recorded_events().is_empty(), "nothing was admitted");

    let (status, said) = s.send("POST", "/api/jobs", rotation(NAME)).await;
    assert_eq!(status, StatusCode::CREATED, "{said}");
}

#[tokio::test]
async fn a_move_between_versions_refuses_to_copy_it_onto_the_step() {
    for (typed, moves) in [(pasted(), false), (NAME.to_string(), true)] {
        let s = stack();
        s.kinds.seed(copying_spec(1, false)).unwrap();
        let (status, said) = s.send("POST", "/api/jobs", rotation(NAME)).await;
        assert_eq!(status, StatusCode::CREATED, "{said}");
        let id = serde_json::from_str::<Value>(&said).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        // The packet's own metadata is not the step's: it is set straight
        // on the row, as an older packet would hold it.
        let job_id = boss_core::job::JobId::from_uuid(id.parse().unwrap());
        let mut job = s.jobs.get_job(&job_id).await.unwrap().unwrap();
        job.metadata["old_token"] = json!(typed);
        s.jobs.update_job(&job).await.unwrap();
        s.kinds.seed(copying_spec(2, true)).unwrap();

        let uri = format!("/api/jobs/{id}/convert");
        let answer = s.send("POST", &uri, json!({"to_version": 2})).await;
        if moves {
            assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        } else {
            s.assert_refused("convert", answer).await;
            let job = s.jobs.get_job(&job_id).await.unwrap().unwrap();
            assert_eq!(job.workflow_version, 1, "the packet did not move");
        }
    }
}
