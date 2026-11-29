//! Packet translation through the PORT on the in-memory adapter (design
//! 429cf74a, backlog f375ae85): the two commit orders of a supersession
//! and an approval, the replay and the taken id. The adapter's one lock
//! is the fence the Pg adapter implements with its transaction.
//!
//! The world is d91c2b7b's shape on 2026-11-16: a publish packet
//! measured, its review held, `approve` unsigned and both terminals
//! waiting, and a supersession that read it unsigned.

use std::collections::BTreeMap;

use boss_core::actor::ActorId;
use boss_core::event::Event;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepStatus, Subject};
use boss_core::publisher::EventStamp;
use boss_jobs::conditional_metadata::Expected;
use boss_jobs::events::{
    JOB_CLOSED, JOB_CREATED, JOB_UPDATED, STEP_CREATED, STEP_UPDATED, step_state_payload,
};
use boss_jobs::packet_translation::{
    Outcome, Refusal, Request, StepExpectation, Terminal, Translation, TranslationBasis,
};
use boss_jobs::{InMemoryJobs, JobsError, JobsRepository};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use serde_json::{Map, Value, json};
use uuid::Uuid;

const SOURCE: u128 = 0xf375_ae85_0000_0000_0000_0000_0000_00a1;
const SUCCESSOR: u128 = 0xf375_ae85_0000_0000_0000_0000_0000_00b1;

fn id(n: u128) -> JobId {
    JobId::from_uuid(Uuid::from_u128(n))
}

fn planted_at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 9, 0, 3, 40).unwrap()
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 16, 0, 10, 0).unwrap()
}

fn rule() -> EventStamp {
    EventStamp::new(
        "jobs",
        ActorId::Automation("rule:a-stale-unsigned-publish-is-superseded-daily".into()),
    )
    .with_timestamp(now())
}

fn david() -> ActorId {
    ActorId::human("emp-david")
}

fn publish(n: u128, metadata: Value) -> Job {
    Job {
        id: id(n),
        status: JobStatus::Open,
        opened_at: Some(planted_at()),
        metadata,
        ..Job::new(
            "publish-to-github",
            Subject::new("custom", "github-mirror"),
            "Publish to the public GitHub mirror",
            "rule:publish-to-github-daily",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 11, 9).unwrap(),
        )
    }
}

fn step(job: &Job, slug: &str, status: StepStatus, order: i32) -> Step {
    let mut s = Step::new(job.id, "task", slug, order);
    s.spec_slug = Some(slug.into());
    s.status = status;
    s
}

async fn admit(repo: &InMemoryJobs, job: &Job, steps: &[Step]) {
    let stamp = rule().with_timestamp(planted_at());
    let job_events = vec![stamp.event(JOB_CREATED, serde_json::to_value(job).unwrap())];
    let step_events: Vec<Event> = steps
        .iter()
        .map(|s| stamp.event(STEP_CREATED, step_state_payload(s)))
        .collect();
    let admission = repo
        .create_job_with_steps_at(job, steps, planted_at(), &job_events, &step_events)
        .await
        .expect("planted");
    assert_eq!(admission, boss_jobs::Admission::Admitted);
}

async fn plant(repo: &InMemoryJobs) {
    let source = publish(SOURCE, json!({"target": "origin/main"}));
    plant_source(repo, source).await;
}

fn source_steps(source: &Job) -> [Step; 5] {
    let mut review = step(source, "review", StepStatus::Ready, 1);
    review.assignee_id = Some("agent-claude".into());
    [
        step(source, "measure", StepStatus::Completed, 0),
        review,
        step(source, "approve", StepStatus::Pending, 2),
        step(source, "superseded", StepStatus::Pending, 3),
        step(source, "pr-opened", StepStatus::Pending, 4),
    ]
}

async fn plant_source(repo: &InMemoryJobs, source: Job) {
    let steps = source_steps(&source);
    admit(repo, &source, &steps).await;
}

/// A historical row whose birth fact could not supply an admission instant,
/// not a new audited birth that the admission boundary now stamps (7d1f0662).
async fn plant_historical_source_without_birth(repo: &InMemoryJobs, source: &Job) {
    assert_eq!(source.opened_at, None);
    repo.create_job_at(source, planted_at(), &[]).await.unwrap();
    let stamp = rule().with_timestamp(planted_at());
    for step in source_steps(source) {
        repo.add_step_at(
            &step,
            planted_at(),
            &[stamp.event(STEP_CREATED, step_state_payload(&step))],
        )
        .await
        .unwrap();
    }
    assert_eq!(
        repo.get_job(&source.id).await.unwrap().unwrap().opened_at,
        None
    );
}

async fn source_step(repo: &InMemoryJobs, slug: &str) -> (Step, boss_jobs::port::StepVersion) {
    repo.list_steps_versioned(&id(SOURCE))
        .await
        .unwrap()
        .into_iter()
        .find(|(s, _)| s.spec_slug.as_deref() == Some(slug))
        .unwrap()
}

/// What the handler's listing saw: every open step of the source at
/// its version, and both edges absent.
async fn observe(repo: &InMemoryJobs) -> Request {
    let source = repo.get_job(&id(SOURCE)).await.unwrap().unwrap();
    let steps = repo.list_steps_versioned(&id(SOURCE)).await.unwrap();
    let observed = steps
        .iter()
        .filter(|(s, _)| !matches!(s.status, StepStatus::Completed | StepStatus::Skipped))
        .map(|(s, v)| StepExpectation {
            id: s.id,
            status: s.status,
            assignee_id: s.assignee_id.clone(),
            version: v.scoped_token(&s.job_id, &s.id),
        })
        .collect();
    let absent = || Expected {
        present: false,
        value: Value::Null,
    };
    let terminal = source_step(repo, "superseded").await.0.id;
    let successor = publish(
        SUCCESSOR,
        json!({"target": "origin/main", "supersedes": id(SOURCE).to_string()}),
    );
    let successor_steps = vec![step(&successor, "measure", StepStatus::Ready, 0)];
    let stamp = rule();
    Request {
        successor_job_events: vec![
            stamp.event(JOB_CREATED, serde_json::to_value(&successor).unwrap()),
        ],
        successor_step_events: successor_steps
            .iter()
            .map(|s| stamp.event(STEP_CREATED, step_state_payload(s)))
            .collect(),
        translation: Translation {
            basis: TranslationBasis {
                source: source.id,
                workflow_kind: source.kind.clone(),
                workflow_version: source.workflow_version,
                steps: observed,
                metadata: BTreeMap::from([
                    ("superseded_by".into(), absent()),
                    ("supersession_translation".into(), absent()),
                ]),
            },
            terminal: Terminal {
                step: terminal,
                outcome: "superseded".into(),
            },
            edges: Map::from_iter([
                ("superseded_by".into(), json!(id(SUCCESSOR).to_string())),
                (
                    "supersession_translation".into(),
                    json!("its approve sign-off was not completed"),
                ),
            ]),
            successor,
            successor_steps,
        },
    }
}

async fn translate(repo: &InMemoryJobs, request: &Request) -> Outcome {
    let stamp = rule();
    repo.translate_packet_at(request, &stamp, prepare_until(), &|job: &Job| {
        vec![stamp.event(JOB_CLOSED, json!({"id": job.id.to_string()}))]
    })
    .await
    .expect("the translation answers")
}

fn prepare_until() -> tokio::time::Instant {
    tokio::time::Instant::now() + boss_events::statement_budget::FIXTURE_BUDGET
}

async fn assert_unchanged(
    repo: &InMemoryJobs,
    before: &Job,
    steps: &[(Step, boss_jobs::port::StepVersion)],
    facts: usize,
) {
    assert_eq!(
        repo.get_job(&before.id).await.unwrap().as_ref(),
        Some(before)
    );
    assert_eq!(repo.list_steps_versioned(&before.id).await.unwrap(), steps);
    assert!(repo.get_job(&id(SUCCESSOR)).await.unwrap().is_none());
    assert_eq!(repo.recorded_events().len(), facts);
}

#[tokio::test]
async fn translation_source_without_admission_instant_is_refused() {
    let repo = InMemoryJobs::new();
    let source = Job {
        opened_at: None,
        ..publish(SOURCE, json!({"target": "origin/main"}))
    };
    plant_historical_source_without_birth(&repo, &source).await;
    let request = observe(&repo).await;
    let steps = repo.list_steps_versioned(&source.id).await.unwrap();
    let facts = repo.recorded_events().len();
    assert_eq!(
        translate(&repo, &request).await,
        Outcome::Refused(Refusal::Invalid(
            "translation source has no recorded opened_at instant"
        ))
    );
    assert_unchanged(&repo, &source, &steps, facts).await;
}

#[tokio::test]
async fn translation_successor_without_admission_instant_is_refused() {
    let repo = InMemoryJobs::new();
    plant(&repo).await;
    let source = repo.get_job(&id(SOURCE)).await.unwrap().unwrap();
    let steps = repo.list_steps_versioned(&source.id).await.unwrap();
    let mut request = observe(&repo).await;
    request.translation.successor.opened_at = None;
    request.successor_job_events = vec![rule().event(
        JOB_CREATED,
        serde_json::to_value(&request.translation.successor).unwrap(),
    )];
    let facts = repo.recorded_events().len();
    assert_eq!(
        translate(&repo, &request).await,
        Outcome::Refused(Refusal::Invalid(
            "translation successor has no recorded opened_at instant"
        ))
    );
    assert_unchanged(&repo, &source, &steps, facts).await;
}

#[tokio::test]
async fn an_existing_step_id_is_not_silently_stolen_from_another_packet() {
    let repo = InMemoryJobs::new();
    plant(&repo).await;
    let source = repo.get_job(&id(SOURCE)).await.unwrap().unwrap();
    let steps = repo.list_steps_versioned(&source.id).await.unwrap();
    let mut request = observe(&repo).await;
    request.translation.successor_steps[0].id = steps[0].0.id;
    request.successor_step_events = vec![rule().event(
        STEP_CREATED,
        step_state_payload(&request.translation.successor_steps[0]),
    )];
    let facts = repo.recorded_events().len();
    let error = repo
        .translate_packet_at(&request, &rule(), prepare_until(), &|_| vec![])
        .await
        .expect_err("the PostgreSQL port also refuses an occupied step id");
    assert!(error.to_string().contains("step id"));
    assert_unchanged(&repo, &source, &steps, facts).await;
}

#[tokio::test]
async fn a_preparation_error_proves_no_write_and_can_retry_the_same_request() {
    let repo = InMemoryJobs::new();
    plant(&repo).await;
    let request = observe(&repo).await;
    let source = repo.get_job(&id(SOURCE)).await.unwrap().unwrap();
    let steps = repo.list_steps_versioned(&source.id).await.unwrap();
    let facts = repo.recorded_events().len();
    let error = repo
        .translate_packet_at(
            &request,
            &rule(),
            boss_events::statement_budget::after_the_measured_stall(),
            &|_| vec![],
        )
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        boss_jobs::packet_translation::Error::NotWritten(JobsError::Storage(_))
    ));
    assert_unchanged(&repo, &source, &steps, facts).await;

    let mut malformed = request.clone();
    malformed.successor_step_events.clear();
    let error = repo
        .translate_packet_at(&malformed, &rule(), prepare_until(), &|_| vec![])
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        boss_jobs::packet_translation::Error::NotWritten(JobsError::Storage(_))
    ));
    assert_unchanged(&repo, &source, &steps, facts).await;
    assert!(matches!(
        translate(&repo, &request).await,
        Outcome::Translated { .. }
    ));
    let facts = repo.recorded_events().len();
    assert_eq!(translate(&repo, &request).await, Outcome::Replayed);
    assert_eq!(repo.recorded_events().len(), facts);
}

#[tokio::test]
async fn an_expired_preparation_can_retry_the_same_logical_request_with_a_fresh_budget() {
    let repo = InMemoryJobs::new();
    plant(&repo).await;
    let request = observe(&repo).await;
    let source = repo.get_job(&id(SOURCE)).await.unwrap().unwrap();
    let steps = repo.list_steps_versioned(&source.id).await.unwrap();
    let facts = repo.recorded_events().len();
    assert!(
        repo.translate_packet_at(
            &request,
            &rule(),
            boss_events::statement_budget::after_the_measured_stall(),
            &|_| vec![],
        )
        .await
        .unwrap_err()
        .to_string()
        .contains("preparation deadline expired")
    );
    assert_unchanged(&repo, &source, &steps, facts).await;
    assert!(matches!(
        translate(&repo, &request).await,
        Outcome::Translated { .. }
    ));
    let facts = repo.recorded_events().len();
    assert_eq!(translate(&repo, &request).await, Outcome::Replayed);
    assert_eq!(repo.recorded_events().len(), facts);
}

/// David's approval through the step door's judged write, on the row
/// as he read it.
async fn approve(
    repo: &InMemoryJobs,
    read: &(Step, boss_jobs::port::StepVersion),
) -> Result<(), JobsError> {
    let mut signed = read.0.clone();
    signed.status = StepStatus::Completed;
    signed.completed_by = Some(david());
    signed.completed_at = Some(now());
    signed.completed_on = Some(now().date_naive());
    let event = EventStamp::new("jobs", david())
        .with_timestamp(now())
        .event(STEP_UPDATED, step_state_payload(&signed));
    repo.update_step_if_unchanged_at(&signed, read.1, now(), &[event])
        .await
}

/// The reviewer's interleaving (run b01f38e1): the listing saw
/// `approve` unsigned, David signed before the write. Neither the
/// successor nor any source change commits, and no fact is recorded.
#[tokio::test]
async fn an_approval_that_commits_first_leaves_no_successor_and_no_supersession() {
    let repo = InMemoryJobs::new();
    plant(&repo).await;
    let request = observe(&repo).await;
    approve(&repo, &source_step(&repo, "approve").await)
        .await
        .expect("David signs first");
    let facts = repo.recorded_events().len();

    assert_eq!(
        translate(&repo, &request).await,
        Outcome::Refused(Refusal::Changed)
    );
    assert!(repo.get_job(&id(SUCCESSOR)).await.unwrap().is_none());
    let source = repo.get_job(&id(SOURCE)).await.unwrap().unwrap();
    assert_eq!(source.status, JobStatus::Open);
    assert!(source.metadata.get("superseded_by").is_none());
    assert!(source.metadata.get("supersession_translation").is_none());
    assert_eq!(
        source_step(&repo, "approve").await.0.status,
        StepStatus::Completed,
        "the signed packet runs to its own terminal"
    );
    assert_eq!(repo.recorded_events().len(), facts, "nothing recorded");
}

/// The other order: the translation commits first. One successor, the
/// source closed on its terminal with the edges, and the approval David
/// judged on the row he read is refused — and so is one on a fresh read.
#[tokio::test]
async fn a_translation_that_commits_first_refuses_the_later_approval() {
    let repo = InMemoryJobs::new();
    plant(&repo).await;
    let request = observe(&repo).await;
    let read_by_david = source_step(&repo, "approve").await;
    let facts = repo.recorded_events().len();

    let Outcome::Translated { source, successor } = translate(&repo, &request).await else {
        panic!("translates");
    };
    assert_eq!(successor, id(SUCCESSOR));
    let standing = repo.get_job(&id(SUCCESSOR)).await.unwrap().unwrap();
    assert_eq!(standing.status, JobStatus::Open);
    assert_eq!(standing.metadata["supersedes"], id(SOURCE).to_string());

    let stored = repo.get_job(&id(SOURCE)).await.unwrap().unwrap();
    assert_eq!(stored, *source, "the answer is the row as stored");
    assert_eq!(stored.status, JobStatus::Closed);
    assert_eq!(stored.metadata["outcome"], "superseded");
    assert_eq!(stored.metadata["superseded_by"], id(SUCCESSOR).to_string());
    assert_eq!(stored.metadata["target"], "origin/main");
    for (slug, status) in [
        ("measure", StepStatus::Completed),
        ("review", StepStatus::Skipped),
        ("approve", StepStatus::Skipped),
        ("superseded", StepStatus::Completed),
        ("pr-opened", StepStatus::Skipped),
    ] {
        assert_eq!(source_step(&repo, slug).await.0.status, status, "{slug}");
    }

    assert!(matches!(
        approve(&repo, &read_by_david).await,
        Err(JobsError::StepChanged { .. })
    ));
    assert!(matches!(
        approve(&repo, &source_step(&repo, "approve").await).await,
        Err(JobsError::TerminalStep { .. })
    ));

    // Every fact of the translation, together: the successor's, the
    // four step writes, the close.
    let kinds: Vec<String> = repo.recorded_events()[facts..]
        .iter()
        .map(|e| e.kind.clone())
        .collect();
    assert_eq!(
        kinds,
        [
            JOB_CREATED,
            STEP_CREATED,
            STEP_UPDATED,
            STEP_UPDATED,
            STEP_UPDATED,
            STEP_UPDATED,
            JOB_UPDATED,
            JOB_CLOSED
        ]
    );
}

/// A redelivered firing sends the same request: the witness the first
/// commit left answers it, and nothing more is written.
#[tokio::test]
async fn an_exact_replay_writes_nothing_more() {
    let repo = InMemoryJobs::new();
    plant(&repo).await;
    let request = observe(&repo).await;
    assert!(matches!(
        translate(&repo, &request).await,
        Outcome::Translated { .. }
    ));
    let facts = repo.recorded_events().len();
    assert_eq!(translate(&repo, &request).await, Outcome::Replayed);
    assert_eq!(repo.recorded_events().len(), facts);
}

/// A packet already under the successor's id is never adopted, and the
/// source does not move.
#[tokio::test]
async fn a_stranger_under_the_successor_id_is_refused() {
    let repo = InMemoryJobs::new();
    plant(&repo).await;
    let mut stranger = publish(SUCCESSOR, json!({}));
    stranger.kind = "backlog-item".into();
    admit(&repo, &stranger, &[]).await;
    let request = observe(&repo).await;
    assert_eq!(
        translate(&repo, &request).await,
        Outcome::Refused(Refusal::SuccessorTaken(id(SUCCESSOR)))
    );
    let source = repo.get_job(&id(SOURCE)).await.unwrap().unwrap();
    assert_eq!(source.status, JobStatus::Open);
    assert_eq!(
        source_step(&repo, "approve").await.0.status,
        StepStatus::Pending
    );
}

use boss_jobs::packet_translation::command::{Command as TranslationCommand, CommandOutcome};
fn command(request: Request) -> TranslationCommand {
    TranslationCommand {
        contract_version: 1,
        idempotency_key: uuid::Uuid::new_v4(),
        request,
    }
}
async fn execute_command(
    repo: &InMemoryJobs,
    command: &TranslationCommand,
) -> Result<CommandOutcome, boss_jobs::packet_translation::Error> {
    let stamp = rule();
    repo.translate_packet_command_at(command, &stamp, prepare_until(), &|job| {
        vec![stamp.event(JOB_CLOSED, json!({"id":job.id.to_string()}))]
    })
    .await
}
#[tokio::test]
async fn immutable_commands_reconcile_only_the_original_actor_and_complete_content() {
    let repo = InMemoryJobs::new();
    plant(&repo).await;
    let request = observe(&repo).await;
    let original = command(request);
    let CommandOutcome::Recorded(receipt) = execute_command(&repo, &original).await.unwrap() else {
        panic!("records original")
    };
    let first = serde_json::to_value(&receipt).unwrap();
    let before = repo.recorded_events().len();
    for field in [
        "metadata",
        "graph",
        "opened_at",
        "basis",
        "event-source",
        "event-kind",
        "event-payload",
    ] {
        let mut changed = original.clone();
        match field {
            "metadata" => {
                changed.request.translation.successor.metadata["meaningful"] = json!("different");
                changed.request.successor_job_events[0] = rule().event(
                    JOB_CREATED,
                    serde_json::to_value(&changed.request.translation.successor).unwrap(),
                );
            }
            "graph" => {
                changed.request.translation.successor_steps[0].title = "different graph".into();
                changed.request.successor_step_events[0] = rule().event(
                    STEP_CREATED,
                    step_state_payload(&changed.request.translation.successor_steps[0]),
                );
            }
            "opened_at" => {
                changed.request.translation.successor.opened_at =
                    Some(rule().timestamp + chrono::Duration::seconds(1));
                changed.request.successor_job_events[0] = rule().event(
                    JOB_CREATED,
                    serde_json::to_value(&changed.request.translation.successor).unwrap(),
                );
            }
            "basis" => changed.request.translation.basis.steps[0].version.push('0'),
            "event-source" => {
                changed.request.successor_job_events[0].source = "another-service".into()
            }
            "event-kind" => changed.request.successor_job_events[0].kind = JOB_CLOSED.into(),
            "event-payload" => {
                changed.request.successor_job_events[0].payload["opaque-provenance"] =
                    json!("changed")
            }
            _ => unreachable!(),
        }
        assert!(
            !original.same_content(&changed).unwrap(),
            "{field} is semantic"
        );
        let answer = execute_command(&repo, &changed).await;
        assert!(
            matches!(
                answer,
                Ok(CommandOutcome::Refused(_))
                    | Err(boss_jobs::packet_translation::Error::NotWritten(_))
            ),
            "{field}: {answer:?}"
        );
        assert_eq!(
            repo.recorded_events().len(),
            before,
            "{field} writes nothing"
        );
    }
    let actor = EventStamp::new(
        "jobs",
        ActorId::Automation("another-translation-actor".into()),
    );
    assert!(matches!(
        repo.translate_packet_command_at(&original, &actor, prepare_until(), &|_| vec![])
            .await
            .unwrap(),
        CommandOutcome::Refused(_)
    ));
    assert!(
        repo.packet_translation_receipt(
            &original.request.translation.basis.source,
            &actor.actor().to_string(),
            original.idempotency_key
        )
        .await
        .unwrap()
        .is_none()
    );
    let mut regenerated = original.clone();
    for fact in regenerated
        .request
        .successor_job_events
        .iter_mut()
        .chain(&mut regenerated.request.successor_step_events)
    {
        fact.id = uuid::Uuid::new_v4();
        fact.timestamp += chrono::Duration::seconds(7);
    }
    assert!(original.same_content(&regenerated).unwrap());
    let CommandOutcome::Reconciled(replayed) = execute_command(&repo, &regenerated).await.unwrap()
    else {
        panic!("reconciles retained original")
    };
    assert_eq!(serde_json::to_value(replayed).unwrap(), first);
    assert_eq!(repo.recorded_events().len(), before);
    let read = repo
        .packet_translation_receipt(
            &original.request.translation.basis.source,
            &rule().actor().to_string(),
            original.idempotency_key,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(serde_json::to_value(read).unwrap(), first);
    let mut another = original.clone();
    another.idempotency_key = uuid::Uuid::new_v4();
    assert!(matches!(
        execute_command(&repo, &another).await.unwrap(),
        CommandOutcome::Refused(_)
    ));
    assert!(
        repo.packet_translation_receipt(
            &another.request.translation.basis.source,
            &rule().actor().to_string(),
            another.idempotency_key
        )
        .await
        .unwrap()
        .is_none()
    );
    assert_eq!(repo.recorded_events().len(), before);
}
#[tokio::test]
async fn a_new_command_cannot_manufacture_a_receipt_for_a_legacy_translation() {
    let repo = InMemoryJobs::new();
    plant(&repo).await;
    let request = observe(&repo).await;
    assert!(matches!(
        translate(&repo, &request).await,
        Outcome::Translated { .. }
    ));
    let original = command(request);
    let before = repo.recorded_events().len();
    assert!(matches!(
        execute_command(&repo, &original).await.unwrap(),
        CommandOutcome::Refused(_)
    ));
    assert!(
        repo.packet_translation_receipt(
            &original.request.translation.basis.source,
            &rule().actor().to_string(),
            original.idempotency_key
        )
        .await
        .unwrap()
        .is_none()
    );
    assert_eq!(repo.recorded_events().len(), before);
}
#[tokio::test]
async fn a_command_over_budget_leaves_no_packet_receipt_or_fact() {
    let repo = InMemoryJobs::new();
    plant(&repo).await;
    let request = observe(&repo).await;
    let mut original = command(request);
    original.request.translation.successor.metadata["large"] =
        json!("x".repeat(boss_jobs::packet_budget::BUDGET));
    original.request.successor_job_events[0] = rule().event(
        JOB_CREATED,
        serde_json::to_value(&original.request.translation.successor).unwrap(),
    );
    let before = repo.recorded_events().len();
    assert!(matches!(
        execute_command(&repo, &original).await,
        Err(boss_jobs::packet_translation::Error::NotWritten(_))
    ));
    assert!(
        repo.get_job(&original.request.translation.successor.id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        repo.get_job(&original.request.translation.basis.source)
            .await
            .unwrap()
            .unwrap()
            .status,
        JobStatus::Open
    );
    assert!(
        repo.packet_translation_receipt(
            &original.request.translation.basis.source,
            &rule().actor().to_string(),
            original.idempotency_key
        )
        .await
        .unwrap()
        .is_none()
    );
    assert_eq!(repo.recorded_events().len(), before);
}

#[tokio::test]
async fn an_oversized_complete_receipt_is_refused_before_the_first_write() {
    let repo = InMemoryJobs::new();
    let source = publish(SOURCE, json!({"large":"x".repeat(650_000)}));
    plant_source(&repo, source).await;
    let mut request = observe(&repo).await;
    request.translation.successor.metadata["large"] = json!("x".repeat(190_000));
    request.successor_job_events[0] = rule().event(
        JOB_CREATED,
        serde_json::to_value(&request.translation.successor).unwrap(),
    );
    let original = command(request);
    original.validate().unwrap();
    let before = repo.recorded_events().len();
    let error = execute_command(&repo, &original).await.unwrap_err();
    assert!(
        matches!(error, boss_jobs::packet_translation::Error::NotWritten(_)),
        "{error:?}"
    );
    assert!(
        repo.get_job(&original.request.translation.successor.id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        repo.get_job(&original.request.translation.basis.source)
            .await
            .unwrap()
            .unwrap()
            .status,
        JobStatus::Open
    );
    assert!(
        repo.packet_translation_receipt(
            &original.request.translation.basis.source,
            &rule().actor().to_string(),
            original.idempotency_key
        )
        .await
        .unwrap()
        .is_none()
    );
    assert_eq!(repo.recorded_events().len(), before);
}
#[tokio::test]
async fn reconciliation_returns_the_historical_result_after_current_rows_move() {
    let repo = InMemoryJobs::new();
    plant(&repo).await;
    let request = observe(&repo).await;
    let original = command(request);
    let CommandOutcome::Recorded(receipt) = execute_command(&repo, &original).await.unwrap() else {
        panic!("records")
    };
    let mut successor = repo
        .get_job(&original.request.translation.successor.id)
        .await
        .unwrap()
        .unwrap();
    successor.title = "later, separately recorded title".into();
    repo.update_job_at(
        &successor,
        JobStatus::Open,
        rule().timestamp,
        &[rule().event(
            boss_jobs::events::JOB_UPDATED,
            serde_json::to_value(&successor).unwrap(),
        )],
    )
    .await
    .unwrap();
    let before = repo.recorded_events().len();
    let CommandOutcome::Reconciled(replayed) = execute_command(&repo, &original).await.unwrap()
    else {
        panic!("reconciles")
    };
    assert_eq!(
        serde_json::to_value(receipt).unwrap(),
        serde_json::to_value(replayed).unwrap()
    );
    assert_eq!(repo.recorded_events().len(), before);
    assert_eq!(
        repo.get_job(&successor.id).await.unwrap().unwrap(),
        successor
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_identical_immutable_commands_reconcile_one_original_receipt() {
    let repo = std::sync::Arc::new(InMemoryJobs::new());
    plant(&repo).await;
    let original = command(observe(&repo).await);
    let before = repo.recorded_events().len();
    let first = {
        let repo = repo.clone();
        let c = original.clone();
        tokio::spawn(async move { execute_command(&repo, &c).await })
    };
    let second = {
        let repo = repo.clone();
        let c = original.clone();
        tokio::spawn(async move { execute_command(&repo, &c).await })
    };
    let answers = [
        first.await.unwrap().unwrap(),
        second.await.unwrap().unwrap(),
    ];
    assert_eq!(
        answers
            .iter()
            .filter(|a| matches!(a, CommandOutcome::Recorded(_)))
            .count(),
        1
    );
    assert_eq!(
        answers
            .iter()
            .filter(|a| matches!(a, CommandOutcome::Reconciled(_)))
            .count(),
        1
    );
    let receipts: Vec<_> = answers
        .into_iter()
        .map(|a| match a {
            CommandOutcome::Recorded(r) | CommandOutcome::Reconciled(r) => {
                serde_json::to_value(r).unwrap()
            }
            _ => panic!("answers original"),
        })
        .collect();
    assert_eq!(receipts[0], receipts[1]);
    assert_eq!(repo.recorded_events().len() - before, 10);
}

#[tokio::test]
async fn extra_state_or_receipt_markers_refuse_before_any_write() {
    for kind in [
        boss_jobs::events::JOB_UPDATED,
        boss_jobs::packet_translation::command::EVENT,
        boss_jobs::packet_translation::command::LINK_EVENT,
    ] {
        let repo = InMemoryJobs::new();
        plant(&repo).await;
        let request = observe(&repo).await;
        let original = command(request);
        let before = repo.recorded_events().len();
        let stamp = rule();
        let result = repo
            .translate_packet_command_at(&original, &stamp, prepare_until(), &|job| {
                vec![stamp.event(kind, serde_json::to_value(job).unwrap())]
            })
            .await;
        assert!(
            matches!(
                result,
                Err(boss_jobs::packet_translation::Error::NotWritten(_))
            ),
            "{kind}: {result:?}"
        );
        assert!(
            repo.get_job(&original.request.translation.successor.id)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            repo.get_job(&original.request.translation.basis.source)
                .await
                .unwrap()
                .unwrap()
                .status,
            JobStatus::Open
        );
        assert_eq!(repo.recorded_events().len(), before);
    }
}
#[tokio::test]
async fn unknown_commands_and_nil_identity_refuse_without_writes() {
    let repo = InMemoryJobs::new();
    plant(&repo).await;
    let request = observe(&repo).await;
    let original = command(request);
    let before = repo.recorded_events().len();
    for version in [0, 2] {
        let mut changed = original.clone();
        changed.contract_version = version;
        assert!(matches!(
            execute_command(&repo, &changed).await,
            Err(boss_jobs::packet_translation::Error::NotWritten(_))
        ));
    }
    let mut changed = original.clone();
    changed.idempotency_key = uuid::Uuid::nil();
    assert!(matches!(
        execute_command(&repo, &changed).await,
        Err(boss_jobs::packet_translation::Error::NotWritten(_))
    ));
    for path in ["outer", "request", "terminal"] {
        let mut wire = serde_json::to_value(&original).unwrap();
        match path {
            "outer" => wire["unknown"] = json!(true),
            "request" => wire["request"]["unknown"] = json!(true),
            "terminal" => wire["request"]["translation"]["terminal"]["unknown"] = json!(true),
            _ => unreachable!(),
        }
        assert!(
            serde_json::from_value::<TranslationCommand>(wire).is_err(),
            "{path}"
        );
    }
    assert_eq!(repo.recorded_events().len(), before);
}

#[tokio::test]
async fn materialized_event_partition_must_match_rows_before_any_write() {
    use boss_core::partition::Partition;
    let mut accepted = Vec::new();
    for side in ["admission", "source"] {
        let repo = InMemoryJobs::new();
        plant(&repo).await;
        let mut request = observe(&repo).await;
        let mut execution = rule();
        if side == "admission" {
            request.successor_job_events[0].payload["_partition"] = json!("simulated");
            request.successor_job_events[0].payload["_simulated"] = json!(true);
        } else {
            execution = execution.with_partition(Partition::Simulated);
        }
        let original = command(request);
        let before = repo.recorded_events().len();
        let result = repo
            .translate_packet_command_at(&original, &execution, prepare_until(), &|job| {
                vec![execution.event(JOB_CLOSED, json!({"id":job.id.to_string()}))]
            })
            .await;
        if matches!(
            result,
            Err(boss_jobs::packet_translation::Error::NotWritten(_))
        ) {
            assert!(
                repo.get_job(&original.request.translation.successor.id)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert_eq!(repo.recorded_events().len(), before);
        } else {
            println!("{side}: {result:?}");
            accepted.push(side);
        }
    }
    assert!(
        accepted.is_empty(),
        "contradictory event partition would make replay differ from rows: {accepted:?}"
    );
}
#[tokio::test]
async fn a_correctly_stamped_non_real_successor_preserves_its_partition() {
    use boss_core::partition::Partition;
    let repo = InMemoryJobs::new();
    plant(&repo).await;
    let mut request = observe(&repo).await;
    request.translation.successor.partition = Partition::Simulated;
    let admission = rule().with_partition(Partition::Simulated);
    request.successor_job_events = vec![admission.event(
        JOB_CREATED,
        serde_json::to_value(&request.translation.successor).unwrap(),
    )];
    request.successor_step_events = request
        .translation
        .successor_steps
        .iter()
        .map(|step| admission.event(STEP_CREATED, step_state_payload(step)))
        .collect();
    let original = command(request);
    let CommandOutcome::Recorded(receipt) = execute_command(&repo, &original).await.unwrap() else {
        panic!("records correctly stamped data")
    };
    assert_eq!(
        repo.get_job(&original.request.translation.successor.id)
            .await
            .unwrap()
            .unwrap()
            .partition,
        Partition::Simulated
    );
    assert_eq!(receipt.source.partition, Partition::Real);
}
