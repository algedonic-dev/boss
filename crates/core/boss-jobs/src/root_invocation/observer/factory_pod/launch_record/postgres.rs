//! PostgreSQL storage for factory seat launch records (design b1a57de0,
//! decision 1; backlog 7bfa8db1): `root_factory_pod_launches`.
//!
//! A record is kept only after [`judge_launch`] judged it, in the same
//! transaction that writes its row and one fact. The invocation is the key
//! and the pod UID is unique, so PostgreSQL itself refuses a second launch
//! for either even past the locks below. Rows are never updated or
//! deleted: a launch record never changes, and the observer reads it for as
//! long as the seat may run.
//!
//! The filer is the stamp's actor: [`judge_launch`] refuses any but the
//! adapter's launcher. The one caller that builds that stamp is the launch
//! route (`super::route`), and it signs as the actor its launcher credential
//! door authenticated, never one a request names.

use super::*;
use boss_core::publisher::EventStamp;
use sqlx::{PgConnection, PgPool, types::Json};

/// One fact per kept launch record, carrying the whole record.
pub const LAUNCH_RECORDED_KIND: &str = "jobs.root_invocation.launch_recorded";

/// The fact's event id, derived from the invocation, so a filer whose
/// commit went unanswered can find the fact by invocation. Derived, never
/// the invocation itself: a launcher chooses that, and must not be able to
/// take an id another fact will need.
fn fact_id(invocation: Uuid) -> Uuid {
    const LAUNCH_FACT: Uuid = Uuid::from_u128(0x6c0f_2b9e_41d7_4a58_9e3c_d5a1_7f20_b864);
    Uuid::new_v5(&LAUNCH_FACT, invocation.as_bytes())
}

/// How many rows one filing can meet: one under its invocation and one
/// under its pod UID. A third means the table no longer holds its own
/// keys, and the read is refused rather than truncated.
const MOST_ROWS_A_FILING_MEETS: i64 = 2;

pub struct PgLaunchRecords {
    pool: PgPool,
}

impl PgLaunchRecords {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Judge and keep one launch record, filed as `stamp`'s actor at
    /// `stamp`'s time.
    ///
    /// `AlreadyRecorded` writes nothing. A lost COMMIT acknowledgment is
    /// `CommitUnknown(invocation)`: the filer reads [`Self::launch`] or files
    /// the same record again, which answers `AlreadyRecorded` if the first
    /// write landed.
    pub async fn record(
        &self,
        record: &LaunchRecord,
        stamp: &EventStamp,
    ) -> Result<LaunchFiling, LaunchRefusal> {
        // Judge the record alone before any lock key is built from it.
        judge_launch(stamp.actor(), record, &[])?;
        let invocation = record.binding.invocation;
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
            .await
            .map_err(storage)?;
        // Bounded, like the attestation filing beside it.
        sqlx::query("SET LOCAL lock_timeout = '2s'")
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        // The same order everywhere, invocation THEN pod: two filings for
        // one invocation, or one pod, wait for each other and the second
        // sees the first, so a race is named Conflicts, not a key violation.
        for key in [
            format!("factory-launch:invocation:{invocation}"),
            format!("factory-launch:pod:{}", record.pod_uid),
        ] {
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
                .bind(key)
                .execute(&mut *tx)
                .await
                .map_err(storage)?;
        }
        let kept = kept_in(&mut tx, invocation, record.pod_uid).await?;
        if judge_launch(stamp.actor(), record, &kept)? == LaunchFiling::AlreadyRecorded {
            // Nothing written; the dropped transaction rolls back.
            return Ok(LaunchFiling::AlreadyRecorded);
        }
        sqlx::query(
            "INSERT INTO root_factory_pod_launches \
             (invocation, pod_uid, launcher, record, recorded_at) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(invocation)
        .bind(record.pod_uid)
        .bind(record.launcher.to_string())
        .bind(Json(record))
        .bind(stamp.timestamp)
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
        let mut fact = stamp.event(
            LAUNCH_RECORDED_KIND,
            serde_json::json!({ "launch": record }),
        );
        fact.id = fact_id(invocation);
        boss_events::outbox::record_event_in_tx(&mut tx, &fact)
            .await
            .map_err(storage)?;
        tx.commit().await.map_err(|error| {
            tracing::warn!(%error, %invocation, "factory launch record commit outcome unknown; read it back");
            LaunchRefusal::CommitUnknown(invocation)
        })?;
        Ok(LaunchFiling::New)
    }

    /// The launch recorded for `invocation`, if any: where the observer
    /// learns which pod to expect without asking that pod.
    pub async fn launch(&self, invocation: Uuid) -> Result<Option<LaunchRecord>, LaunchRefusal> {
        let mut conn = self.pool.acquire().await.map_err(storage)?;
        let row: Option<Json<LaunchRecord>> = sqlx::query_scalar(
            "SELECT record FROM root_factory_pod_launches WHERE invocation = $1",
        )
        .bind(invocation)
        .fetch_optional(&mut *conn)
        .await
        .map_err(storage)?;
        row.map(|row| decoded(row, invocation, None)).transpose()
    }
}

/// Every record kept under `invocation` or `pod_uid`, each checked to
/// answer for one of them.
async fn kept_in(
    conn: &mut PgConnection,
    invocation: Uuid,
    pod_uid: Uuid,
) -> Result<Vec<LaunchRecord>, LaunchRefusal> {
    let rows: Vec<Json<LaunchRecord>> = sqlx::query_scalar(
        "SELECT record FROM root_factory_pod_launches \
         WHERE invocation = $1 OR pod_uid = $2 LIMIT $3",
    )
    .bind(invocation)
    .bind(pod_uid)
    .bind(MOST_ROWS_A_FILING_MEETS + 1)
    .fetch_all(conn)
    .await
    .map_err(storage)?;
    if rows.len() as i64 > MOST_ROWS_A_FILING_MEETS {
        tracing::warn!(%invocation, %pod_uid, "more launch records than their keys allow; refusing the read");
        return Err(LaunchRefusal::Unavailable);
    }
    rows.into_iter()
        .map(|row| decoded(row, invocation, Some(pod_uid)))
        .collect()
}

/// A decoded row answers only for the keys it was read by. The schema's
/// CHECKs already tie the JSONB to its columns; this refuses one that would
/// answer for another launch regardless.
fn decoded(
    row: Json<LaunchRecord>,
    invocation: Uuid,
    pod_uid: Option<Uuid>,
) -> Result<LaunchRecord, LaunchRefusal> {
    let record = row.0;
    if record.binding.invocation != invocation && Some(record.pod_uid) != pod_uid {
        tracing::warn!(%invocation, "a stored launch record answers for another launch");
        return Err(LaunchRefusal::Unavailable);
    }
    Ok(record)
}

fn storage(error: impl std::fmt::Display) -> LaunchRefusal {
    // The SQL or transport cause stays where the operator reads it.
    tracing::warn!(%error, "factory launch record storage refused before commit");
    LaunchRefusal::Unavailable
}

#[cfg(test)]
mod tests;
