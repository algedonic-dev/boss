//! The replay of an evidence externalisation (backlog 4f8783fb, design
//! 6ab85352 point 5 — the reader half of the repair door, ahead of its
//! writer). The door will record `jobs.job.evidence_externalised`: the
//! shrunken row, as `jobs.job.updated` carries it, plus the keys it moved
//! to the file store. A rebuild from the log must reproduce that row —
//! until this car the kind fell to the unknown arm, so the row it
//! describes was silently not rebuilt — and must prove each reference
//! names exactly the original it replaced. One that does not (a deleted
//! value dressed as a reference, a second key moved unlisted) is applied,
//! because the log cannot change, but counted and warned by name, never
//! passed in silence. And a reference whose hash is right still names
//! nothing if its file was never stored, so the replay reads each moved
//! file back from the store it is given, and counts what it could not
//! read as unknown (backlog 065b9d3c).

use boss_core::{
    actor::ActorId,
    evidence::{
        Encoding, EvidenceRef, EvidenceStore, GetRefusal, JSON_MIME, PutRefusal, Stored,
        externalise_json, sha256_hex,
    },
    job::{Job, JobStatus, Priority, Subject},
    publisher::EventStamp,
};
use boss_jobs::externalise::MOVED_KEY;
use boss_jobs::{JobsRepository, PgJobs};
use serde_json::{Value, json};

fn day() -> chrono::NaiveDate {
    chrono::NaiveDate::from_ymd_opt(2026, 11, 27).unwrap()
}

async fn open(jobs: &dyn JobsRepository, metadata: Value) -> Job {
    let mut job = Job::new(
        "user-feedback",
        Subject::new("custom", "fixture"),
        "Evidence-heavy",
        "agent-test",
        Priority::Standard,
        day(),
    );
    job.status = JobStatus::Open;
    job.metadata = metadata;
    job.opened_at = Some(chrono::Utc::now());
    // The create is on the record, as the jobs API's is: the replay
    // rebuilds the row from it.
    let created = EventStamp::new("jobs", ActorId::Automation("test".into())).event(
        boss_jobs::events::JOB_CREATED,
        serde_json::to_value(&job).unwrap(),
    );
    jobs.create_job_at(&job, chrono::Utc::now(), &[created])
        .await
        .unwrap();
    job
}

async fn stored(jobs: &dyn JobsRepository, job: &Job) -> Job {
    jobs.get_job(&job.id).await.unwrap().unwrap()
}

async fn drain(pool: &sqlx::PgPool) {
    let bus: std::sync::Arc<dyn boss_core::port::EventBus> = boss_testing::RecordingEventBus::new();
    boss_events::outbox::drain_outbox_once(pool, &bus, 500)
        .await
        .expect("relay drain");
}

/// The reference a writer stores for `value`: its json-v1 bytes.
fn reference_to(value: &Value) -> Value {
    let bytes = serde_json::to_vec(value).unwrap();
    EvidenceRef {
        file_id: uuid::Uuid::new_v4(),
        sha256: sha256_hex(&bytes),
        size_bytes: bytes.len() as u64,
        mime: JSON_MIME.into(),
        encoding: Encoding::JsonV1,
    }
    .to_value()
}

/// Record the event the repair door will stage for `row`, the shrunken
/// row, having moved `moved`.
async fn record_externalisation(pool: &sqlx::PgPool, row: &Job, moved: &[&str]) {
    let mut payload = serde_json::to_value(row).unwrap();
    payload["_actor"] = json!(ActorId::Automation("test".into()).to_string());
    payload[MOVED_KEY] = json!(moved);
    sqlx::query(
        "INSERT INTO audit_log (event_id, kind, source, timestamp, payload) \
         VALUES ($1, $2, 'jobs', now(), $3)",
    )
    .bind(uuid::Uuid::new_v4())
    .bind(boss_jobs::events::JOB_EVIDENCE_EXTERNALISED)
    .bind(payload)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_externalisation_replays_to_its_row_and_each_reference_names_its_original() {
    let db = boss_testing::TestDb::new().await;
    let jobs = PgJobs::new(db.pool.clone());
    let original = json!({"at": "2026-10-05", "notes": "n".repeat(90_000)});
    let job = open(
        &jobs,
        json!({"checkpoint": original, "receipt": "r".repeat(80_000), "kept": true}),
    )
    .await;
    drain(&db.pool).await;
    let live = stored(&jobs, &job).await;

    // The row the door leaves: both large values by reference.
    let mut shrunk = live.clone();
    shrunk.metadata["checkpoint"] = reference_to(&live.metadata["checkpoint"]);
    shrunk.metadata["receipt"] = reference_to(&live.metadata["receipt"]);
    record_externalisation(&db.pool, &shrunk, &["checkpoint", "receipt"]).await;

    let report = boss_jobs::rebuild_jobs_and_steps(&db.pool)
        .await
        .expect("rebuild");
    let rebuilt = stored(&jobs, &job).await;
    assert_eq!(
        rebuilt.metadata, shrunk.metadata,
        "the replay applies the externalisation's row"
    );
    assert_eq!(rebuilt.status, JobStatus::Open);
    assert_eq!(report.externalisations_unverified, 0, "{report}");
    assert!(
        report.to_string().contains("externalisations_unverified=0"),
        "{report}"
    );
    // Given no file store, the replay read no file, and says so: the
    // references judged true against the log, which is not the same as
    // their files existing (backlog 065b9d3c).
    assert_eq!(report.externalisations_unread, 1, "{report}");
    assert!(
        report.to_string().contains("externalisations_unread=1"),
        "{report}"
    );

    // The original is still in the log, byte for byte, and it is the
    // bytes the reference names.
    let first: Value = sqlx::query_scalar(
        "SELECT payload FROM audit_log WHERE kind = 'jobs.job.created' AND payload->>'id' = $1",
    )
    .bind(job.id.to_string())
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let kept = serde_json::to_vec(&first["metadata"]["checkpoint"]).unwrap();
    let named = EvidenceRef::from_value(&rebuilt.metadata["checkpoint"])
        .expect("a reference")
        .expect("well formed");
    named
        .verify(&kept)
        .expect("the reference names the original");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_externalisation_that_lost_its_original_is_counted_by_name() {
    let db = boss_testing::TestDb::new().await;
    let jobs = PgJobs::new(db.pool.clone());
    let job = open(
        &jobs,
        json!({"receipt": "r".repeat(80_000), "kept": true, "note": "short"}),
    )
    .await;
    drain(&db.pool).await;
    let live = stored(&jobs, &job).await;

    // A reference to other bytes: the original it claims to keep is not
    // the one it replaced.
    let mut forged = live.clone();
    forged.metadata["receipt"] = reference_to(&json!("not the original"));
    record_externalisation(&db.pool, &forged, &["receipt"]).await;
    let report = boss_jobs::rebuild_jobs_and_steps(&db.pool)
        .await
        .expect("rebuild");
    assert_eq!(report.externalisations_unverified, 1, "{report}");
    assert_eq!(
        stored(&jobs, &job).await.metadata,
        forged.metadata,
        "applied, because the log cannot change, and counted"
    );

    // A true reference, but a second key removed without being listed:
    // an externalisation may move nothing else.
    let other = open(
        &jobs,
        json!({"receipt": "r".repeat(80_000), "note": "short"}),
    )
    .await;
    drain(&db.pool).await;
    let live = stored(&jobs, &other).await;
    let mut smuggled = live.clone();
    smuggled.metadata["receipt"] = reference_to(&live.metadata["receipt"]);
    smuggled.metadata.as_object_mut().unwrap().remove("note");
    record_externalisation(&db.pool, &smuggled, &["receipt"]).await;
    let report = boss_jobs::rebuild_jobs_and_steps(&db.pool)
        .await
        .expect("rebuild");
    assert_eq!(
        report.externalisations_unverified, 2,
        "the forged reference again, and the unlisted removal: {report}"
    );
    assert_eq!(stored(&jobs, &other).await.metadata, smuggled.metadata);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_externalisation_that_changes_the_job_owner_is_unverified() {
    let db = boss_testing::TestDb::new().await;
    let jobs = PgJobs::new(db.pool.clone());
    let job = open(&jobs, json!({"receipt": "r".repeat(80_000)})).await;
    drain(&db.pool).await;
    let live = stored(&jobs, &job).await;

    let mut changed = live.clone();
    changed.metadata["receipt"] = reference_to(&live.metadata["receipt"]);
    changed.owner_id = "agent-other".into();
    record_externalisation(&db.pool, &changed, &["receipt"]).await;

    let report = boss_jobs::rebuild_jobs_and_steps(&db.pool)
        .await
        .expect("rebuild");
    assert_eq!(report.externalisations_unverified, 1, "{report}");
    assert_eq!(
        stored(&jobs, &job).await,
        changed,
        "the immutable event is still replayed and its disagreement is counted"
    );
}

/// The file store in memory: what it holds, and whether it answers.
#[derive(Default)]
struct Files {
    held: std::sync::Mutex<std::collections::HashMap<uuid::Uuid, Vec<u8>>>,
    dark: bool,
}

#[async_trait::async_trait]
impl EvidenceStore for Files {
    async fn put(&self, bytes: &[u8], _: &str) -> Result<Stored, PutRefusal> {
        let file_id = uuid::Uuid::new_v4();
        self.held.lock().unwrap().insert(file_id, bytes.to_vec());
        Ok(Stored {
            file_id,
            sha256: sha256_hex(bytes),
            size_bytes: bytes.len() as u64,
        })
    }
    async fn get(&self, file_id: uuid::Uuid) -> Result<Vec<u8>, GetRefusal> {
        if self.dark {
            return Err(GetRefusal::Unreadable("GET /api/files -> 503".into()));
        }
        self.held
            .lock()
            .unwrap()
            .get(&file_id)
            .cloned()
            .ok_or_else(|| GetRefusal::Absent("GET /api/files -> 404".into()))
    }
}

/// Backlog 065b9d3c: each reference below names its original's bytes
/// exactly, so the log alone judges all three kept. Only a read of the
/// store tells the stored one from a file never stored and a file that
/// holds other bytes.
#[tokio::test(flavor = "multi_thread")]
async fn a_rebuild_given_the_store_reads_each_moved_file_back() {
    let db = boss_testing::TestDb::new().await;
    let jobs = PgJobs::new(db.pool.clone());
    let files = Files::default();
    let mut rows = Vec::new();
    for fault in ["stored", "never stored", "other bytes"] {
        let job = open(
            &jobs,
            json!({"receipt": format!("{fault} {}", "r".repeat(80_000))}),
        )
        .await;
        drain(&db.pool).await;
        let live = stored(&jobs, &job).await;
        let mut shrunk = live.clone();
        shrunk.metadata["receipt"] = match fault {
            "never stored" => reference_to(&live.metadata["receipt"]),
            _ => {
                let kept = externalise_json(&files, &live.metadata["receipt"])
                    .await
                    .unwrap();
                if fault == "other bytes" {
                    files
                        .held
                        .lock()
                        .unwrap()
                        .insert(kept.file_id, b"\"not the original\"".to_vec());
                }
                kept.to_value()
            }
        };
        record_externalisation(&db.pool, &shrunk, &["receipt"]).await;
        rows.push((job, shrunk));
    }

    let report = boss_jobs::rebuild_jobs_and_steps_reading(&db.pool, Some(&files))
        .await
        .expect("rebuild");
    assert_eq!(
        report.externalisations_unverified, 2,
        "the file never stored and the file holding other bytes: {report}"
    );
    assert_eq!(report.externalisations_unread, 0, "{report}");
    for (job, shrunk) in &rows {
        assert_eq!(
            stored(&jobs, job).await.metadata,
            shrunk.metadata,
            "applied, because the log cannot change, and counted"
        );
    }

    // A store that does not answer proves nothing either way.
    let dark = Files {
        dark: true,
        ..Files::default()
    };
    let report = boss_jobs::rebuild_jobs_and_steps_reading(&db.pool, Some(&dark))
        .await
        .expect("rebuild");
    assert_eq!(report.externalisations_unverified, 0, "{report}");
    assert_eq!(report.externalisations_unread, 3, "{report}");
}
