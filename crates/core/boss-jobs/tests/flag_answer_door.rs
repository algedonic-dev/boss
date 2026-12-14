//! `POST /api/jobs/{id}/flags/{flag}/answer` — the person a flag owes a
//! decision answers it, signed in as themselves (design 59728673 car 3,
//! D6; backlog 274148b2).
//!
//! The design's own tests for this car: each of the three answer kinds
//! (approve the proposal, choose another, reply) is recorded on the job as
//! `decision_<at>_<person>`, clears the flag with `jobs.flag.cleared`, and
//! leaves the job's steps as they were; and the pod door is refused. The
//! pod's doors sign as `claude@algedonic.dev`, which the jobs API resolves
//! to `agent-claude`, so both spellings are refused here, beside an
//! automation. Nothing a refused answer sends is written or published.

use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::flags::{CLEARED, FLAGS_KEY};
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::owner_resolution::RosterLookup;
use boss_jobs::{InMemoryJobs, JobsRepository};
use boss_policy_client::{AccessTier, Action, Resource, Scope, User};
use boss_policy_client::{FakePolicyClient, PolicyClient};
use boss_testing::RecordingEventBus;
use chrono::NaiveDate;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const ID: &str = "00000000-0000-4000-8000-0000000f1a3a";

/// The people roster: David is the one active employee.
struct Roster;

#[async_trait]
impl RosterLookup for Roster {
    async fn active_holders(&self, role: &str) -> Result<Vec<String>, String> {
        Ok(if role == "platform-admin" {
            vec!["emp-david".into()]
        } else {
            Vec::new()
        })
    }
    async fn is_active_employee(&self, id: &str) -> Result<bool, String> {
        Ok(id == "emp-david")
    }
}

fn user(id: &str) -> User {
    User {
        id: id.to_string(),
        role: "platform-admin".to_string(),
        access_tier: AccessTier::User,
        territory_account_ids: vec![],
        direct_report_ids: vec![],
        department: Some("it".into()),
    }
}

fn build_app() -> (Router, Arc<InMemoryJobs>, Arc<RecordingEventBus>) {
    let jobs = Arc::new(InMemoryJobs::new());
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let publisher = DomainPublisher::new(bus_dyn, "jobs");
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow(
                "platform-admin",
                Action::Create,
                Resource::job(),
                Scope::All,
            )
            .allow(
                "platform-admin",
                Action::Update,
                Resource::job(),
                Scope::All,
            )
            .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
            .build(),
    );
    let mut state = JobsApiState::minimal(
        jobs.clone(),
        bus.clone(),
        publisher,
        policy,
        Arc::new(boss_clock_client::WallClockClient),
    );
    state.roster = Some(Arc::new(Roster));
    (router(state), jobs, bus)
}

async fn send(
    app: &Router,
    who: &User,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/json")
                .header("x-boss-user", serde_json::to_string(who).unwrap())
                .body(match body {
                    Some(b) => Body::from(b.to_string()),
                    None => Body::empty(),
                })
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let v = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, v)
}

fn job_id() -> JobId {
    JobId::from_uuid(Uuid::parse_str(ID).unwrap())
}

/// An open job with a live build step, flagged by the agent that holds
/// it. Answers the flag's id.
async fn flagged(app: &Router, jobs: &Arc<InMemoryJobs>) -> String {
    let job = Job {
        id: job_id(),
        status: JobStatus::Open,
        ..Job::new(
            "backlog-item",
            Subject::new("custom", "/it/backlog"),
            "A job that owes a person a decision",
            "emp-david",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 12, 13).unwrap(),
        )
    };
    jobs.create_job(&job).await.unwrap();
    let mut build = Step::new(job.id, "task", "Build the change", 0);
    build.spec_slug = Some("build".into());
    build.status = StepStatus::Active;
    build.assignee_id = Some("agent-claude".into());
    build.metadata = json!({ "at": "build" });
    jobs.add_step(&build).await.unwrap();
    let (status, body) = send(
        app,
        &user("agent-claude"),
        "POST",
        &format!("/api/jobs/{ID}/flags"),
        Some(json!({
            "question": "Prune audit_log past 90 days?",
            "context_md": "28.2 GiB, never pruned since 2026-09-16.",
            "proposal": "Keep 90 days, archive the rest to the forge.",
            "why": "a retention policy is the operator's",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    body["flag"]["id"].as_str().unwrap().to_string()
}

fn answer_uri(flag: &str) -> String {
    format!("/api/jobs/{ID}/flags/{flag}/answer")
}

async fn stored(jobs: &Arc<InMemoryJobs>) -> Value {
    jobs.get_job(&job_id()).await.unwrap().unwrap().metadata
}

fn decisions(metadata: &Value) -> Vec<(String, Value)> {
    metadata
        .as_object()
        .unwrap()
        .iter()
        .filter(|(k, _)| k.starts_with("decision_"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// The steps as stored, in the shape a comparison can hold: the answer
/// never moves one (D6: "steps untouched").
async fn steps_of(jobs: &Arc<InMemoryJobs>) -> Vec<(String, String, Option<String>, Value)> {
    jobs.list_steps(&job_id())
        .await
        .unwrap()
        .into_iter()
        .map(|s| {
            (
                s.title.clone(),
                format!("{:?}", s.status),
                s.assignee_id.clone(),
                s.metadata.clone(),
            )
        })
        .collect()
}

/// One answer by David, and everything D6 says it leaves behind: the
/// decision key, the cleared flag, the event, the untouched steps.
async fn answered_by_david(answer: Value, chosen: Value) -> Value {
    let (app, jobs, bus) = build_app();
    let flag = flagged(&app, &jobs).await;
    let steps_before = steps_of(&jobs).await;

    let (status, body) = send(
        &app,
        &user("emp-david"),
        "POST",
        &answer_uri(&flag),
        Some(answer.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["event_published"], true, "{body}");

    let md = stored(&jobs).await;
    let found = decisions(&md);
    assert_eq!(found.len(), 1, "one decision recorded: {md}");
    let (key, decision) = &found[0];
    assert!(
        key.starts_with("decision_") && key.ends_with("_emp-david"),
        "decision_<at>_<person>: {key}"
    );
    assert_eq!(body["decision_key"], key.as_str(), "{body}");
    assert_eq!(decision["flag_id"], flag.as_str());
    assert_eq!(decision["by"], "emp-david");
    assert_eq!(decision["kind"], answer["kind"]);
    assert_eq!(decision["question"], "Prune audit_log past 90 days?");
    assert_eq!(
        decision["proposal"],
        "Keep 90 days, archive the rest to the forge."
    );
    assert_eq!(decision["chosen"], chosen, "{decision}");

    let list = md[FLAGS_KEY].as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["cleared_by"], "emp-david");
    assert!(list[0]["cleared_at"].is_string(), "{}", list[0]);
    assert_eq!(list[0]["answer"]["decision_key"], key.as_str());
    assert_eq!(
        list[0]["question"], "Prune audit_log past 90 days?",
        "the flag keeps what was raised"
    );

    let (_, open) = send(&app, &user("emp-david"), "GET", "/api/flags", None).await;
    assert_eq!(open["count"], 0, "the flag is no longer open: {open}");

    let cleared = bus.events_by_kind(CLEARED);
    assert_eq!(cleared.len(), 1, "one jobs.flag.cleared");
    assert_eq!(cleared[0].payload["job_id"], ID);
    assert_eq!(cleared[0].payload["flag_id"], flag.as_str());
    assert_eq!(cleared[0].payload["decision_key"], key.as_str());

    assert_eq!(
        steps_of(&jobs).await,
        steps_before,
        "an answer leaves the job's steps as they were"
    );
    decision.clone()
}

// D6, the first kind: approve the proposal as written. The proposal is
// what was chosen.
#[tokio::test]
async fn approving_records_the_proposal_as_the_decision_and_clears_the_flag() {
    answered_by_david(
        json!({ "kind": "approve" }),
        json!("Keep 90 days, archive the rest to the forge."),
    )
    .await;
}

// D6, the second kind: choose another, in the person's own words.
#[tokio::test]
async fn choosing_another_records_the_persons_choice_and_clears_the_flag() {
    let decision = answered_by_david(
        json!({ "kind": "choose", "text": "Keep 30 days; archive nothing yet." }),
        json!("Keep 30 days; archive nothing yet."),
    )
    .await;
    assert_eq!(decision["text"], "Keep 30 days; archive nothing yet.");
}

// D6, the third kind: reply, which decides nothing; the flagger reads it
// and acts through the ordinary steps.
#[tokio::test]
async fn replying_records_the_reply_and_clears_the_flag_choosing_nothing() {
    let decision = answered_by_david(
        json!({ "kind": "reply", "text": "How big is it in the archive's format?" }),
        Value::Null,
    )
    .await;
    assert_eq!(decision["text"], "How big is it in the archive's format?");
}

// D6, the refusal: the pod door is an agent, under its login or its
// resolved id, and an automation is not a person either. Each is refused
// by the person rule; nothing is written and nothing published.
#[tokio::test]
async fn the_pod_door_and_every_other_non_person_is_refused() {
    let (app, jobs, bus) = build_app();
    let flag = flagged(&app, &jobs).await;
    let before = stored(&jobs).await;
    for who in [
        "agent-claude",
        "claude@algedonic.dev",
        "automation:train-conductor",
    ] {
        let (status, body) = send(
            &app,
            &user(who),
            "POST",
            &answer_uri(&flag),
            Some(json!({ "kind": "approve" })),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{who}: {body}");
        assert!(
            body["error"]
                .as_str()
                .unwrap_or("")
                .contains("person's own sign-in"),
            "{who}: the refusal names the rule: {body}"
        );
    }
    assert_eq!(stored(&jobs).await, before, "nothing written");
    assert!(bus.events_by_kind(CLEARED).is_empty(), "nothing published");
}

// The body: a kind the door does not know, a choice or reply with no
// text, and text beside an approval (which takes the proposal as
// written) are each refused by name, and nothing is written.
#[tokio::test]
async fn a_malformed_answer_is_refused_by_name_and_nothing_is_written() {
    let (app, jobs, _) = build_app();
    let flag = flagged(&app, &jobs).await;
    let before = stored(&jobs).await;
    for (body, names) in [
        (json!({}), "kind"),
        (json!({ "kind": "veto" }), "veto"),
        (json!({ "kind": "choose" }), "text"),
        (json!({ "kind": "reply", "text": "  " }), "text"),
        (json!({ "kind": "approve", "text": "and also" }), "choose"),
    ] {
        let (status, answer) = send(
            &app,
            &user("emp-david"),
            "POST",
            &answer_uri(&flag),
            Some(body.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {answer}");
        assert!(
            answer["error"].as_str().unwrap_or("").contains(names),
            "{body}: {answer}"
        );
    }
    assert_eq!(stored(&jobs).await, before, "nothing written");
}

// A flag is answered once: a second answer is a 409 naming who answered
// it and when; a flag the job does not hold is a 404.
#[tokio::test]
async fn a_flag_is_answered_once_and_an_unknown_one_is_not_found() {
    let (app, jobs, bus) = build_app();
    let flag = flagged(&app, &jobs).await;
    let david = user("emp-david");
    let (status, _) = send(
        &app,
        &david,
        "POST",
        &answer_uri(&flag),
        Some(json!({ "kind": "approve" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, again) = send(
        &app,
        &david,
        "POST",
        &answer_uri(&flag),
        Some(json!({ "kind": "reply", "text": "second thoughts" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{again}");
    assert_eq!(again["cleared_by"], "emp-david", "{again}");
    assert_eq!(bus.events_by_kind(CLEARED).len(), 1, "one clear");

    let (status, body) = send(
        &app,
        &david,
        "POST",
        &answer_uri("no-such-flag"),
        Some(json!({ "kind": "approve" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

// The decision is the answer door's to write: the metadata PATCH refuses
// a `decision_` key, so no other door records a person's decision for
// them, and the job PUT keeps the stored decisions over its body.
#[tokio::test]
async fn no_other_writer_can_forge_or_erase_a_decision() {
    let (app, jobs, _) = build_app();
    let flag = flagged(&app, &jobs).await;
    let agent = user("agent-claude");
    let (status, body) = send(
        &app,
        &agent,
        "PATCH",
        &format!("/api/jobs/{ID}/metadata"),
        Some(json!({ "decision_20261213T200000Z_emp-david": { "kind": "approve" } })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(decisions(&stored(&jobs).await).is_empty(), "nothing forged");

    let david = user("emp-david");
    let (status, _) = send(
        &app,
        &david,
        "POST",
        &answer_uri(&flag),
        Some(json!({ "kind": "approve" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let recorded = decisions(&stored(&jobs).await);

    let (_, mut read) = send(&app, &david, "GET", &format!("/api/jobs/{ID}"), None).await;
    let md = read["metadata"].as_object_mut().unwrap();
    md.retain(|k, _| !k.starts_with("decision_"));
    md.insert(
        "decision_20261213T200001Z_emp-david".into(),
        json!({ "kind": "approve", "chosen": "forged" }),
    );
    let put = json!({
        "id": read["id"], "kind": read["kind"], "subject": read["subject"],
        "title": read["title"], "owner_id": read["owner_id"], "status": read["status"],
        "priority": read["priority"], "opened_on": read["opened_on"],
        "metadata": read["metadata"], "tags": read["tags"],
    });
    let (status, answer) = send(&app, &agent, "PUT", &format!("/api/jobs/{ID}"), Some(put)).await;
    assert!(status.is_success(), "{answer}");
    assert_eq!(
        decisions(&stored(&jobs).await),
        recorded,
        "the stored decisions win over the body"
    );
}
