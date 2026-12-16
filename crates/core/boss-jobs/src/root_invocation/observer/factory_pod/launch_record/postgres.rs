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

use super::super::cycle::RecordedFactoryLaunches;
use super::*;
use boss_core::publisher::EventStamp;
use chrono::{DateTime, Utc};
use serde_json::Value;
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
/// keys, and the read is refused rather than truncated: as
/// [`LaunchRefusal::Malformed`], for it is what is stored and no outage.
const MOST_ROWS_A_FILING_MEETS: i64 = 2;

/// The most launches one answer of [`PgLaunchRecords::unfinished`] lists. A
/// bound on the answer, not on how many seats may run: a longer list is cut,
/// says so, and goes on from where it stopped.
pub const MOST_UNFINISHED_LISTED: usize = 100;

/// Part of an adapter's unfinished launches, oldest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnfinishedLaunches {
    /// `cut` means there are more, after the last invocation listed here.
    Listed { invocations: Vec<Uuid>, cut: bool },
    /// The invocation to go on from has no launch of this adapter, so
    /// nothing was listed. Never an empty list: that says all have finished.
    NoSuchLaunch,
}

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
        let row: Option<Value> = sqlx::query_scalar(
            "SELECT record FROM root_factory_pod_launches WHERE invocation = $1",
        )
        .bind(invocation)
        .fetch_optional(&mut *conn)
        .await
        .map_err(storage)?;
        row.map(|row| decoded(row, invocation, None)).transpose()
    }

    /// `adapter`'s launches that still need watching (design 3c174524 D1),
    /// oldest first, starting after the launch of `after` or at the oldest.
    ///
    /// UNFINISHED is either of two things. No Stopped is kept for exactly
    /// this launch, its binding and its pod both; or an actor still owns
    /// through the invocation, its stop not yet recorded as that owner's
    /// release (`root_invocation::released`). Whatever cannot be read as one
    /// of those ends leaves the launch listed.
    ///
    /// WHY IT GOES ON FROM AN INVOCATION. A launch can stay unfinished for
    /// good: a pod that vanished before anyone saw it stop waits for a
    /// person. Oldest first alone would let [`MOST_UNFINISHED_LISTED`] of
    /// those hide every later launch. A launch's place never changes, so a
    /// reader that asks again after the last one it was given until the
    /// answer is not cut meets every launch that stood unfinished all that
    /// while. One recorded meanwhile with an earlier time than the place
    /// reached is met by the next reading from the start.
    ///
    /// It answers invocations, not records: a malformed record is listed like
    /// any other and named by the lookup of it ([`Self::launch`]), so one
    /// cannot hide the rest. A launch belongs to the adapter its binding
    /// names, as for that lookup.
    ///
    /// The answer is bounded and the work is not: finished launches are kept
    /// for ever and each call reads past them. Measured 2026-12-16 on a
    /// worker: 0.4 s for 100,000 launches with ten unfinished.
    pub async fn unfinished(
        &self,
        adapter: &str,
        after: Option<Uuid>,
    ) -> Result<UnfinishedLaunches, LaunchRefusal> {
        let mut conn = self.pool.acquire().await.map_err(storage)?;
        let from: Option<DateTime<Utc>> = match after {
            None => None,
            Some(after) => {
                let recorded_at = sqlx::query_scalar(
                    "SELECT recorded_at FROM root_factory_pod_launches \
                     WHERE invocation = $1 AND record #>> '{binding,adapter}' = $2",
                )
                .bind(after)
                .bind(adapter)
                .fetch_optional(&mut *conn)
                .await
                .map_err(storage)?;
                // Compared with nothing, the read below would list nothing.
                let Some(recorded_at) = recorded_at else {
                    return Ok(UnfinishedLaunches::NoSuchLaunch);
                };
                Some(recorded_at)
            }
        };
        // Two halves and not one OR, so PostgreSQL may hash each. Nothing is
        // cast: a stored value that is no uuid must not fail the whole list.
        let mut invocations: Vec<Uuid> = sqlx::query_scalar(
            "SELECT invocation FROM ( \
               SELECT l.recorded_at, l.invocation FROM root_factory_pod_launches l \
               WHERE l.record #>> '{binding,adapter}' = $1 AND NOT EXISTS ( \
                 SELECT 1 FROM root_lifecycle_attestations a \
                 WHERE a.invocation = l.invocation AND a.harness_incarnation = l.pod_uid \
                   AND a.attestation #> '{observation,binding}' = l.record -> 'binding' \
                   AND a.attestation #>> '{observation,state}' = 'stopped') \
               UNION \
               SELECT l.recorded_at, l.invocation FROM root_factory_pod_launches l \
               JOIN root_invocation_ownership o \
                 ON o.state #>> '{latest,request,binding,invocation}' = l.invocation::text \
               WHERE l.record #>> '{binding,adapter}' = $1 \
                 AND o.state #>> '{latest,observation,state}' IS DISTINCT FROM 'stopped' \
             ) unfinished \
             WHERE $2::timestamptz IS NULL OR (recorded_at, invocation) > ($2, $3) \
             ORDER BY recorded_at, invocation LIMIT $4",
        )
        .bind(adapter)
        .bind(from)
        .bind(after)
        .bind(MOST_UNFINISHED_LISTED as i64 + 1)
        .fetch_all(&mut *conn)
        .await
        .map_err(storage)?;
        let cut = invocations.len() > MOST_UNFINISHED_LISTED;
        invocations.truncate(MOST_UNFINISHED_LISTED);
        Ok(UnfinishedLaunches::Listed { invocations, cut })
    }
}

#[async_trait::async_trait]
impl RecordedFactoryLaunches for PgLaunchRecords {
    async fn launch(&self, invocation: Uuid) -> Result<Option<LaunchRecord>, LaunchRefusal> {
        PgLaunchRecords::launch(self, invocation).await
    }
}

/// Every record kept under `invocation` or `pod_uid`, each checked to
/// answer for one of them.
async fn kept_in(
    conn: &mut PgConnection,
    invocation: Uuid,
    pod_uid: Uuid,
) -> Result<Vec<LaunchRecord>, LaunchRefusal> {
    let rows: Vec<Value> = sqlx::query_scalar(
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
        return Err(LaunchRefusal::Malformed);
    }
    rows.into_iter()
        .map(|row| decoded(row, invocation, Some(pod_uid)))
        .collect()
}

/// A stored row as the launch record it must be, answering only for the keys
/// it was read by. It is read as JSON first and judged here, so a row that is
/// no launch record is [`LaunchRefusal::Malformed`] and never the outage a
/// failed read is (review 80e647cb A2). The schema's CHECKs already tie the
/// JSONB to its columns; this refuses one that would answer for another
/// launch regardless.
fn decoded(
    row: Value,
    invocation: Uuid,
    pod_uid: Option<Uuid>,
) -> Result<LaunchRecord, LaunchRefusal> {
    let record: LaunchRecord = serde_json::from_value(row).map_err(|error| {
        tracing::warn!(%error, %invocation, "a stored launch record cannot be read as one");
        LaunchRefusal::Malformed
    })?;
    if record.binding.invocation != invocation && Some(record.pod_uid) != pod_uid {
        tracing::warn!(%invocation, "a stored launch record answers for another launch");
        return Err(LaunchRefusal::Malformed);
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
