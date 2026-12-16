//! THE STATION REQUEST A CLAIM WAS MADE UNDER LIVES AND DIES WITH THE RUN
//! EDGE (design 928cb553 D1, backlog eb0a3925 F2). Every write that takes
//! `agent_run` off a step, or puts another run in its place, takes
//! `claim_request` off with it, and no writer has to know the key exists:
//! the releases below send exactly what the CLI and the dispatcher's
//! handlers sent before it did.
//!
//! One table, judged by BOTH adapters, because the rule is spelled in SQL
//! in one and in Rust in the other.

use boss_core::job::{Job, JobStatus, Priority, Step, StepId, StepStatus, Subject};
use boss_core::publisher::EventStamp;
use boss_jobs::agent_runs::EDGE_KEY;
use boss_jobs::agent_runs::claim_request::{CLAIM_REQUEST_KEY, tie_expectation};
use boss_jobs::port::JobsError;
use boss_jobs::{InMemoryJobs, JobsRepository, PgJobs};
use serde_json::{Map, Value, json};

const HOLDER: &str = "agent-claude";
const OTHER: &str = "agent-codex";
const RUN: &str = "5b1d2c3e-0000-4000-8000-00000000000a";
const NEXT_RUN: &str = "5b1d2c3e-0000-4000-8000-00000000000b";
const REQUEST: &str = "6b1d2c3e-0000-4000-8000-000000000001";

fn stamp() -> EventStamp {
    EventStamp::new("jobs", boss_core::actor::ActorId::automation("test"))
}

fn object(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap()
}

/// A step as a station pull left it, its run tied or not yet.
async fn pulled<R: JobsRepository>(repo: &R, status: StepStatus, run: Option<&str>) -> StepId {
    let job = Job {
        status: JobStatus::Open,
        ..Job::new(
            "backlog-item",
            Subject::new("custom", "/it/backlog"),
            "A step a station pull claimed",
            "emp-owner",
            Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 12, 16).unwrap(),
        )
    };
    let mut step = Step::new(job.id, "task", "Build it", 0);
    step.spec_slug = Some("build".into());
    step.status = status;
    step.assignee_id = Some(HOLDER.into());
    step.metadata = json!({ CLAIM_REQUEST_KEY: REQUEST, "notes": "kept" });
    if let Some(run) = run {
        step.metadata[EDGE_KEY] = json!(run);
    }
    repo.create_job(&job).await.unwrap();
    repo.add_step(&step).await.unwrap();
    step.id
}

/// One way the edge comes off a step, or does not.
enum Act {
    Merge(Value),
    Claim(&'static str),
}

async fn judge<R: JobsRepository>(repo: &R) {
    use StepStatus::{Active, Ready};
    let released = json!({"why": "w", "by": HOLDER, "at": "2026-12-16T02:00:00Z"});
    let cases = [
        (
            "boss step release, boss step unname and a dispatch's hand-back",
            Active,
            Some(RUN),
            Act::Merge(json!({EDGE_KEY: null, "released": released})),
            false,
        ),
        (
            "the same release of a claim whose robot died before its run was tied",
            Active,
            None,
            Act::Merge(json!({EDGE_KEY: null, "released": released})),
            false,
        ),
        (
            "the dispatcher's reclaim, changes-return and age-out handlers",
            Active,
            Some(RUN),
            Act::Merge(json!({EDGE_KEY: null, "reclaim_token": "t"})),
            false,
        ),
        (
            "another run put in place of the tied one",
            Active,
            Some(RUN),
            Act::Merge(json!({EDGE_KEY: NEXT_RUN})),
            false,
        ),
        (
            "a claim by name of a step freed with its run still named, by a new holder",
            Ready,
            Some(RUN),
            Act::Claim(OTHER),
            false,
        ),
        (
            "the same by the holder it still names",
            Ready,
            Some(RUN),
            Act::Claim(HOLDER),
            false,
        ),
        (
            "the holder's claim by name of a pulled step no run was tied to",
            Active,
            None,
            Act::Claim(HOLDER),
            false,
        ),
        // What ends nothing.
        (
            "the tie itself",
            Active,
            None,
            Act::Merge(json!({EDGE_KEY: RUN})),
            true,
        ),
        (
            "the tie sent twice",
            Active,
            Some(RUN),
            Act::Merge(json!({EDGE_KEY: RUN})),
            true,
        ),
        (
            "an unrelated merge",
            Active,
            Some(RUN),
            Act::Merge(json!({"note": "n"})),
            true,
        ),
        (
            "the holder's idempotent re-claim of the step its run is working",
            Active,
            Some(RUN),
            Act::Claim(HOLDER),
            true,
        ),
    ];
    for (name, status, run, act, kept) in cases {
        let id = pulled(repo, status, run).await;
        let after = match &act {
            Act::Merge(patch) => repo
                .merge_step_metadata_at(&id, &object(patch.clone()), &stamp())
                .await
                .unwrap(),
            Act::Claim(actor) => {
                // A holder the route names displaceable, as `claimed_for`
                // and a nomination are: what lets a new one take the step.
                repo.claim_step_displacing_at(&id, actor, &[HOLDER.into()], &stamp(), &[])
                    .await
                    .unwrap()
            }
        };
        assert_eq!(
            after.metadata.get(CLAIM_REQUEST_KEY).is_some(),
            kept,
            "{name}: {}",
            after.metadata
        );
        assert_eq!(
            repo.get_step(&id).await.unwrap().unwrap().metadata,
            after.metadata,
            "{name}: the answer is the row"
        );
        assert_eq!(after.metadata["notes"], "kept", "{name}");
    }

    // A completion keeps the edge, which the delivery rule follows, and
    // so keeps the request. Nothing can be tied to the step after it.
    let id = pulled(repo, Active, None).await;
    let mut done = repo.get_step(&id).await.unwrap().unwrap();
    let expect = tie_expectation(&json!(done));
    done.status = StepStatus::Completed;
    repo.update_step(&done).await.unwrap();
    let tie = repo
        .merge_step_metadata_guarded_at(
            &id,
            &object(json!({EDGE_KEY: RUN})),
            &stamp(),
            None,
            Some(&expect),
        )
        .await;
    assert!(
        matches!(tie, Err(JobsError::TerminalStep { .. })),
        "{tie:?}"
    );
}

/// A RELEASE AND A NEW CLAIM BETWEEN THE READ AND THE TIE (design
/// 928cb553 D2). The step is ACTIVE, held by the same agent, with no run
/// edge: exactly what the first robot read. Only the request differs, and
/// the tie is refused on it.
async fn a_reclaimed_step_refuses_the_first_pulls_tie<R: JobsRepository>(repo: &R) {
    let id = pulled(repo, StepStatus::Active, None).await;
    let first = tie_expectation(&json!(repo.get_step(&id).await.unwrap().unwrap()));
    let release = object(json!({EDGE_KEY: null, "released": {"why": "w"}}));
    repo.merge_step_metadata_at(&id, &release, &stamp())
        .await
        .unwrap();
    let tie = async || {
        repo.merge_step_metadata_guarded_at(
            &id,
            &object(json!({EDGE_KEY: RUN})),
            &stamp(),
            None,
            Some(&first),
        )
        .await
    };
    let refused = tie().await;
    assert!(
        matches!(refused, Err(JobsError::StepChanged { .. })),
        "given back: {refused:?}"
    );
    repo.claim_step_at(&id, HOLDER, &stamp(), &[])
        .await
        .unwrap();
    let refused = tie().await;
    assert!(
        matches!(refused, Err(JobsError::StepChanged { .. })),
        "claimed again: {refused:?}"
    );
    let row = repo.get_step(&id).await.unwrap().unwrap();
    assert!(row.metadata.get(EDGE_KEY).is_none(), "{}", row.metadata);
}

#[tokio::test]
async fn in_memory_every_end_of_the_run_edge_ends_the_claim_request() {
    let repo = InMemoryJobs::new();
    judge(&repo).await;
    a_reclaimed_step_refuses_the_first_pulls_tie(&repo).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn in_postgres_every_end_of_the_run_edge_ends_the_claim_request() {
    let db = boss_testing::TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    judge(&repo).await;
    a_reclaimed_step_refuses_the_first_pulls_tie(&repo).await;
}
