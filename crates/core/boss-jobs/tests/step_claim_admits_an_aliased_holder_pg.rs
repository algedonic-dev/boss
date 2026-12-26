//! THE CLAIM DOOR ADMITS ITS OWN HOLDER SPELLED BY ALIAS (backlog
//! d7fef617). Postgres half of the claim CAS, because the alias relation
//! is a table (`actor_aliases`, design 6fda05ae) and the CAS is one SQL
//! statement.
//!
//! Measured 2026-09-19 00:50Z on the second live `boss dispatch`
//! (da925366): the dispatcher's executor lane had nominated the step
//! with the raw env spelling `claude@algedonic.dev`; the jobs API's
//! login door rewrote the same actor's claim to `agent-claude`; and the
//! CAS (`assignee_id IS NULL OR assignee_id = $2`) answered 409
//! {holder: claude@algedonic.dev, status: ready} to the very actor named
//! as holder. The other half of the fix nominates the registered id, but
//! every step nominated BEFORE it landed still holds the alias, so the
//! CAS itself admits a holder that is an alias of the claimant and
//! rewrites the holder to the registered id in the same transaction —
//! and refuses everyone else exactly as before.

use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepId, StepStatus, Subject};
use boss_jobs::JobsRepository;
use boss_jobs::port::JobsError;
use boss_testing::TestDb;
use chrono::NaiveDate;
use uuid::Uuid;

#[path = "support/qualified_slice_writers.rs"]
mod slice_writer_controls;

#[tokio::test(flavor = "multi_thread")]
async fn deferred_backlog_claim_refuses_before_writes_in_postgres() {
    let db = TestDb::new().await;
    let repo = boss_jobs::PgJobs::new(db.pool.clone());
    let id = seeded_step(&repo, AGENT).await;
    let step = repo.get_step(&id).await.unwrap().unwrap();

    // Load a stored deferral into the isolated Postgres fixture.
    let replace = |metadata: serde_json::Value| {
        sqlx::query("UPDATE jobs SET metadata = $2 WHERE id = $1")
            .bind(*step.job_id.inner().as_uuid())
            .bind(metadata)
            .execute(&db.pool)
    };
    replace(serde_json::json!({"waiting_until": {
        "until": "the prerequisite lands", "why": "sequencing the programme",
        "decided_by": "emp-owner", "by": "emp-owner", "at": "2026-01-01T00:00:00Z"
    }}))
    .await
    .unwrap();
    let counts = || {
        sqlx::query_as::<_, (i64, i64)>(
            "SELECT (SELECT count(*) FROM event_outbox), (SELECT count(*) FROM step_resource_claims)",
        ).fetch_one(&db.pool)
    };
    let before = counts().await.unwrap();
    let stamp = boss_core::publisher::EventStamp::new(
        "jobs",
        boss_core::actor::ActorId::automation("test"),
    );
    let result = repo.claim_step_at(&id, AGENT, &stamp, &[]).await;
    assert!(
        matches!(result, Err(ref error) if error.to_string().contains("the prerequisite lands")),
        "{result:?}"
    );
    assert_eq!(repo.get_step(&id).await.unwrap().unwrap(), step);
    assert_eq!(counts().await.unwrap(), before);

    replace(serde_json::json!({})).await.unwrap();
    assert_eq!(
        repo.claim_step_at(&id, AGENT, &stamp, &[])
            .await
            .unwrap()
            .status,
        StepStatus::Active
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn slice_qualification_has_no_ordinary_postgres_runtime_writer() {
    let db = TestDb::new().await;
    let repo = boss_jobs::PgJobs::new(db.pool.clone());
    slice_writer_controls::exercise(&repo, || async {
        sqlx::query_scalar::<_, serde_json::Value>(
            "SELECT COALESCE(jsonb_agg(to_jsonb(e) ORDER BY id), '[]'::jsonb) FROM event_outbox e",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap()
    })
    .await;
}

/// The one live pair, seeded by the migration that opened the alias
/// table — the same rows `an_agent_login_resolves_to_its_registered_identity`
/// reads.
const ALIAS: &str = "claude@algedonic.dev";
const AGENT: &str = "agent-claude";

#[tokio::test(flavor = "multi_thread")]
async fn slice_unknown_at_the_authoritative_pg_claim_has_no_writes() {
    let db = TestDb::new().await;
    let repo = boss_jobs::PgJobs::new(db.pool.clone());
    let id = seeded_step(&repo, AGENT).await;
    let mut bound = repo.get_step(&id).await.unwrap().unwrap();
    bound.metadata = serde_json::json!({"claim_contract":"qualified-slice-v1", "slice_qualification":{"generation":1}});
    repo.update_step_at(&bound, chrono::Utc::now(), &[])
        .await
        .unwrap();
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let result = repo
        .claim_step_at(
            &id,
            AGENT,
            &boss_core::publisher::EventStamp::new(
                "jobs",
                boss_core::actor::ActorId::automation("test"),
            ),
            &[],
        )
        .await;
    assert!(
        matches!(result, Err(JobsError::SelectionConflict(ref cause)) if cause.contains("slice readiness UNKNOWN")),
        "{result:?}"
    );
    assert_eq!(repo.get_step(&id).await.unwrap().unwrap(), bound);
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(after, before);
    let legacy = seeded_step(&repo, AGENT).await;
    assert!(
        repo.claim_step_at(
            &legacy,
            AGENT,
            &boss_core::publisher::EventStamp::new(
                "jobs",
                boss_core::actor::ActorId::automation("test")
            ),
            &[]
        )
        .await
        .is_ok()
    );
    let mut active = repo.get_step(&legacy).await.unwrap().unwrap();
    active.metadata = bound.metadata.clone();
    repo.update_step_at(&active, chrono::Utc::now(), &[])
        .await
        .unwrap();
    let before_active: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let result = repo
        .claim_step_at(
            &legacy,
            AGENT,
            &boss_core::publisher::EventStamp::new(
                "jobs",
                boss_core::actor::ActorId::automation("test"),
            ),
            &[],
        )
        .await;
    assert!(
        matches!(result, Err(JobsError::SelectionConflict(ref cause)) if cause.contains("slice readiness UNKNOWN")),
        "{result:?}"
    );
    assert_eq!(repo.get_step(&legacy).await.unwrap().unwrap(), active);
    let after_active: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(after_active, before_active);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slice_binding_committed_after_the_client_read_is_judged_under_the_pg_claim_lock() {
    let db = TestDb::new().await;
    let repo = std::sync::Arc::new(boss_jobs::PgJobs::new(db.pool.clone()));
    let id = seeded_step(&repo, AGENT).await;
    let stale = repo.get_step(&id).await.unwrap().unwrap();
    assert!(stale.metadata.get("slice_qualification").is_none());
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let mut writer = db.pool.begin().await.unwrap();
    let writer_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *writer)
        .await
        .unwrap();
    // Qualification writer is deliberately not enabled in this car. This
    // isolated fixture plants its late state under the real PostgreSQL lock.
    sqlx::query("UPDATE steps SET metadata=$2 WHERE id=$1")
        .bind(*id.inner().as_uuid())
        .bind(serde_json::json!({"claim_contract":"qualified-slice-v1", "slice_qualification":{"generation":1}}))
        .execute(&mut *writer).await.unwrap();
    let claimant = repo.clone();
    let mut claim = tokio::spawn(async move {
        claimant
            .claim_step_at(
                &id,
                AGENT,
                &boss_core::publisher::EventStamp::new(
                    "jobs",
                    boss_core::actor::ActorId::automation("test"),
                ),
                &[],
            )
            .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            tokio::select! {
                _ = &mut claim => panic!("claim finished before its actual writer lock was observed"),
                waiting = sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND $1=ANY(pg_blocking_pids(pid)))").bind(writer_pid).fetch_one(&db.pool) => {
                    if waiting.unwrap() { break; }
                }
            }
            tokio::task::yield_now().await;
        }
    }).await.expect("actual claim reaches the late writer's lock");
    writer.commit().await.unwrap();
    let result = claim.await.unwrap();
    assert!(
        matches!(result, Err(JobsError::SelectionConflict(ref cause)) if cause.contains("slice readiness UNKNOWN")),
        "{result:?}"
    );
    let stored = repo.get_step(&id).await.unwrap().unwrap();
    assert_eq!(stored.status, StepStatus::Ready);
    assert_eq!(stored.assignee_id, stale.assignee_id);
    assert!(stored.metadata.get("slice_qualification").is_some());
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(after, before, "the refused claimant wrote no outbox fact");
}

async fn seeded_step(repo: &boss_jobs::PgJobs, holder: &str) -> StepId {
    let job_id = JobId::from_uuid(Uuid::new_v4());
    let job = Job {
        id: job_id,
        status: JobStatus::Open,
        metadata: serde_json::json!({}),
        ..Job::new(
            "backlog-item",
            Subject::new("custom", "/it/backlog"),
            "Nominated before the lane resolved aliases",
            "emp-owner",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 9, 19).unwrap(),
        )
    };
    let mut step = Step::new(job_id, "task", "Build it", 0).with_assignee(holder);
    step.spec_slug = Some("build".into());
    step.status = StepStatus::Ready;
    repo.create_job(&job).await.unwrap();
    repo.add_step(&step).await.unwrap();
    step.id
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claim_as_the_registered_id_takes_a_step_held_by_its_alias() {
    let db = TestDb::new().await;
    let repo = boss_jobs::PgJobs::new(db.pool.clone());
    let step_id = seeded_step(&repo, ALIAS).await;

    let won = repo
        .claim_step_at(
            &step_id,
            AGENT,
            &boss_core::publisher::EventStamp::new(
                "jobs",
                boss_core::actor::ActorId::automation("test"),
            ),
            &[],
        )
        .await
        .expect("the holder, spelled by its registered id, claims its own step");
    assert_eq!(won.status, StepStatus::Active);
    assert_eq!(
        won.assignee_id.as_deref(),
        Some(AGENT),
        "the holder is rewritten to the registered id: one spelling from here on"
    );
    let after = repo.get_step(&step_id).await.unwrap().unwrap();
    assert_eq!(after.assignee_id.as_deref(), Some(AGENT));

    // And the re-claim by the same actor stays the idempotent no-op it
    // was: active, held by the registered id.
    let again = repo
        .claim_step_at(
            &step_id,
            AGENT,
            &boss_core::publisher::EventStamp::new(
                "jobs",
                boss_core::actor::ActorId::automation("test"),
            ),
            &[],
        )
        .await
        .expect("re-claim by the holder");
    assert_eq!(again.assignee_id.as_deref(), Some(AGENT));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_step_held_by_someone_else_still_refuses_the_claim() {
    let db = TestDb::new().await;
    let repo = boss_jobs::PgJobs::new(db.pool.clone());
    let step_id = seeded_step(&repo, "emp-someone-else").await;

    let lost = repo
        .claim_step_at(
            &step_id,
            AGENT,
            &boss_core::publisher::EventStamp::new(
                "jobs",
                boss_core::actor::ActorId::automation("test"),
            ),
            &[],
        )
        .await;
    match lost {
        Err(JobsError::ClaimConflict { holder, status }) => {
            assert_eq!(holder.as_deref(), Some("emp-someone-else"));
            assert_eq!(status, "ready");
        }
        other => panic!("a step held by another actor must conflict, got {other:?}"),
    }
    let after = repo.get_step(&step_id).await.unwrap().unwrap();
    assert_eq!(
        after.assignee_id.as_deref(),
        Some("emp-someone-else"),
        "the refused claim wrote nothing"
    );
    assert_eq!(after.status, StepStatus::Ready);
}

/// The relation is directional: the ALIAS is not admitted to a step
/// the registered id holds. The door never signs a request as the
/// alias any more, so this claimant is an unresolved login — and an
/// unresolved login is not the holder.
#[tokio::test(flavor = "multi_thread")]
async fn the_alias_is_not_admitted_to_a_step_the_registered_id_holds() {
    let db = TestDb::new().await;
    let repo = boss_jobs::PgJobs::new(db.pool.clone());
    let step_id = seeded_step(&repo, AGENT).await;

    let lost = repo
        .claim_step_at(
            &step_id,
            ALIAS,
            &boss_core::publisher::EventStamp::new(
                "jobs",
                boss_core::actor::ActorId::automation("test"),
            ),
            &[],
        )
        .await;
    match lost {
        Err(JobsError::ClaimConflict { holder, status }) => {
            assert_eq!(holder.as_deref(), Some(AGENT));
            assert_eq!(status, "ready");
        }
        other => panic!("the alias must not take the registered id's step, got {other:?}"),
    }
}
