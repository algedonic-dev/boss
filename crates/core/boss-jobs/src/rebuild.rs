//! Rebuild the `jobs` + `steps` projections from `audit_log`.
//!
//! Second projection rebuilder in the event-canonical arc (after
//! `boss-messages`). See `docs/design/projection-rebuilders.md`.
//!
//! Event topology — only the **state events** drive the rebuild;
//! the **marker events** (`status_changed`, `closed`, `completed`,
//! `signed_off`, `corrected`, `repinned`) are informational duplicates
//! and are skipped. `signed_off` is checked, not applied: a marker whose
//! stamp no state event carries is counted in
//! [`RebuildReport::sign_offs_unreproduced`] (backlog f146a13a).
//!
//! State events:
//! - `jobs.job.created`  — full Job row → INSERT
//! - `jobs.job.updated`  — full Job row → UPSERT (UPDATE if exists,
//!   INSERT if not — tolerates missing CREATE in pre-enrichment
//!   audit slices)
//! - `jobs.job.evidence_externalised` — full Job row → UPSERT, after
//!   checking that each key it moved to the file store holds a
//!   reference to exactly the value it replaced and that nothing else
//!   moved (backlog 4f8783fb, [`crate::externalise`]), then reading
//!   each moved file back from the store the rebuild is given (backlog
//!   065b9d3c); one that does not hold is applied and counted in
//!   [`RebuildReport::externalisations_unverified`], and one whose files
//!   were not read in [`RebuildReport::externalisations_unread`]
//! - `jobs.step.created` — full Step row → INSERT
//! - `jobs.step.updated` — full Step row → UPSERT
//! - `jobs.step.stamps_invalidated` — the stamps an edit voided
//!   (design 87329a13): each listed stamp on the row marked dead; an
//!   event from before the list existed voids every stamp alive on the
//!   row at that point, which is what the edit that emitted it left
//!   stale. And a void is permanent: a later state event whose payload
//!   carries a dead stamp alive (every payload written before voids
//!   existed) does not revive it — the upsert keeps the row's voids.
//!
//! Schema columns `created_at` / `updated_at` get filled from the
//! audit_log row's own `timestamp` field — the event-time recorded
//! by `DomainPublisher.emit`. Same shape as Layer 2 of the
//! immutable-audit-log: events are the canonical clock, projections
//! follow.

use boss_core::evidence::EvidenceStore;
use boss_core::job::{Job, SignOffStamp, Step};
use boss_core::partition::Partition;
use boss_events::replay::{Applied, replay_projection_checked};
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use tracing::warn;

use crate::externalise::ReadBack;
use crate::postgres::{
    blocked_by_uuids, job_status_str, priority_number, priority_str, step_status_str, subject_parts,
};

/// Advisory-lock key for the jobs/steps rebuilder, derived from the
/// projection name so it is distinct from every other rebuilder's key.
const REBUILD_LOCK_KEY: i64 = boss_core::rebuild::lock_key("jobs");

#[derive(Debug, thiserror::Error)]
pub enum RebuildError {
    #[error("storage: {0}")]
    Storage(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RebuildReport {
    pub events_processed: u64,
    pub events_skipped: u64,
    pub jobs_inserted: u64,
    pub jobs_updated: u64,
    pub steps_inserted: u64,
    pub steps_updated: u64,
    /// Stamps a `jobs.step.stamps_invalidated` event voided.
    pub stamps_voided: u64,
    /// `jobs.step.signed_off` markers whose stamp no state event in the
    /// log carries (backlog f146a13a). Every marker the sign-off door
    /// wrote before the append recorded its own STEP_UPDATED lacks a
    /// `stamped_at`, so a stamp only such a marker recorded — one no
    /// later edit or completion carried — cannot be rebuilt exactly.
    /// The rebuild does not invent it: it leaves it off the row and
    /// counts it here, one warning per marker, so a replay that differs
    /// from the live row says so. A marker whose payload does not parse
    /// is counted here too (backlog 25590ca4): it records that a stamp
    /// was made and cannot say which, so nothing can show it carried —
    /// and no evidence is not a pass.
    pub sign_offs_unreproduced: u64,
    /// `jobs.job.closed_over_bound` closes whose replayed row does not
    /// hash to the `row_sha256` the live close recorded (backlog
    /// b96df4f8). The delta is the only record of that row after the
    /// close, so a mismatch says the replay did not reproduce it — most
    /// likely a column an earlier event never carried exactly. Counted
    /// and warned per close, never passed in silence, and not a stop: the
    /// log cannot change, so failing here would make every later rebuild
    /// impossible over one packet.
    pub bounded_closes_unreproduced: u64,
    /// `jobs.job.evidence_externalised` events whose row changes more
    /// than the listed replacements, or whose references disagree with
    /// their original bytes (backlog 4f8783fb, design 6ab85352 point 5),
    /// or whose file the store says it does not hold or holds other
    /// bytes under (backlog 065b9d3c). Applied, warned per event and
    /// counted, as an unreproduced bounded close is: the log cannot
    /// change, and the originals stay in the earlier state events.
    pub externalisations_unverified: u64,
    /// `jobs.job.evidence_externalised` events whose references judged
    /// true against the log but whose files this replay could not read:
    /// no file store was given to it, or the store did not answer
    /// (backlog 065b9d3c). Unknown, not verified: a reference whose hash
    /// is right still names nothing if its file was never stored, so a
    /// replay that did not read the file must not count it as checked.
    pub externalisations_unread: u64,
}

/// The operator's one-line summary: EVERY counter, `name=value`.
/// Destructured, not field-by-field, so a counter added to the report
/// is a compile error here until it is printed — `boss-jobs-rebuild`
/// listed six by hand and left out the two that say a replay differs
/// from the live rows (backlog 25590ca4).
impl std::fmt::Display for RebuildReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let RebuildReport {
            events_processed,
            events_skipped,
            jobs_inserted,
            jobs_updated,
            steps_inserted,
            steps_updated,
            stamps_voided,
            sign_offs_unreproduced,
            bounded_closes_unreproduced,
            externalisations_unverified,
            externalisations_unread,
        } = self;
        write!(
            f,
            "events_processed={events_processed} events_skipped={events_skipped} \
             jobs_inserted={jobs_inserted} jobs_updated={jobs_updated} \
             steps_inserted={steps_inserted} steps_updated={steps_updated} \
             stamps_voided={stamps_voided} sign_offs_unreproduced={sign_offs_unreproduced} \
             bounded_closes_unreproduced={bounded_closes_unreproduced} \
             externalisations_unverified={externalisations_unverified} \
             externalisations_unread={externalisations_unread}"
        )
    }
}

/// What a `jobs.step.signed_off` marker says about the stamp it
/// announces. No `stamped_at`: the door never wrote one, so this names
/// a stamp but cannot rebuild it.
#[derive(Debug, Clone, serde::Deserialize)]
struct SignedOff {
    step_id: String,
    role: String,
    authority_id: String,
    shape_hash: String,
    /// Absent on every marker written before presence existed.
    #[serde(default)]
    presence_nonce: Option<String>,
    #[serde(skip)]
    audit_id: i64,
    /// This marker is the Nth the replay has seen on its step naming
    /// the same stamp identity — see [`SignedOff::carried_by`].
    #[serde(skip)]
    ordinal: usize,
}

impl SignedOff {
    /// Whether `st` could be the stamp this marker announced — as close
    /// to `SignOffStamp::same_stamp` as a marker without its instant
    /// allows.
    fn names(&self, st: &SignOffStamp) -> bool {
        st.role == self.role
            && st.authority_id == self.authority_id
            && st.shape_hash == self.shape_hash
            && (self.presence_nonce.is_none() || st.presence_nonce == self.presence_nonce)
    }

    /// Whether `other` announces a stamp this marker cannot tell apart
    /// from its own.
    fn same_identity(&self, other: &SignedOff) -> bool {
        self.role == other.role
            && self.authority_id == other.authority_id
            && self.shape_hash == other.shape_hash
            && self.presence_nonce == other.presence_nonce
    }

    /// Whether `stamps` carry this marker's stamp, matched BY COUNT
    /// (backlog 25590ca4): the Nth marker of one identity needs N stamps
    /// it names. A marker with no nonce cannot tell a same-shape re-sign
    /// by the same person from the stamp an edit killed, so one dead
    /// stamp used to "carry" both markers and the second stamp's loss
    /// passed. Requiring a LIVE match instead would miscount the other
    /// way: before f146a13a an edit that moved the shape recorded, after
    /// the marker, the stamp it had just killed — carried, and dead.
    fn carried_by(&self, stamps: &[SignOffStamp]) -> bool {
        stamps.iter().filter(|st| self.names(st)).count() >= self.ordinal
    }
}

/// Drop every row in `steps` and `jobs` and replay every
/// `jobs.job.*` / `jobs.step.*` event from `audit_log` in id order.
/// Wrapped in a single transaction holding an advisory lock for the
/// duration — concurrent writes block briefly.
///
/// No file store is given, so every evidence externalisation whose
/// references judge true is counted in
/// [`RebuildReport::externalisations_unread`]: this crate has no
/// file-store dependency (design 6ab85352 point 3), and a replay that
/// did not read the files must not say they were checked (backlog
/// 065b9d3c). [`rebuild_jobs_and_steps_reading`] reads them.
pub async fn rebuild_jobs_and_steps(pool: &PgPool) -> Result<RebuildReport, RebuildError> {
    rebuild_jobs_and_steps_reading(pool, None).await
}

/// [`rebuild_jobs_and_steps`], reading each evidence externalisation's
/// moved references back from `store` (backlog 065b9d3c): a file the
/// store does not hold, or holds other bytes under, is counted in
/// [`RebuildReport::externalisations_unverified`] and warned naming the
/// event, the job, the key and the file; a store that does not answer
/// counts the event in [`RebuildReport::externalisations_unread`].
pub async fn rebuild_jobs_and_steps_reading(
    pool: &PgPool,
    store: Option<&dyn EvidenceStore>,
) -> Result<RebuildReport, RebuildError> {
    let mut report = RebuildReport::default();
    // Sign-off markers whose stamp the replay has not yet seen carried
    // by a state event, keyed by step id (backlog f146a13a). The append
    // records its STEP_UPDATED BEFORE its marker, so a marker checks the
    // row as it stands; before that car an edit's STEP_UPDATED came
    // AFTER the marker, so a later state event clears one.
    let mut uncarried: std::collections::HashMap<String, Vec<SignedOff>> =
        std::collections::HashMap::new();
    // Every marker seen, by step id, so each new one knows its ordinal
    // among the markers it cannot tell apart (backlog 25590ca4).
    let mut seen: std::collections::HashMap<String, Vec<SignedOff>> =
        std::collections::HashMap::new();
    // Markers whose payload names no stamp (backlog 25590ca4).
    let mut unparseable: u64 = 0;

    // Steps cascade on jobs deletion (FK ON DELETE CASCADE), but we
    // delete steps first to make the order explicit and to make the
    // rebuild work even if the cascade is ever loosened.
    let conserved = std::sync::Mutex::new(std::collections::HashMap::new());
    let resource_ledger = std::sync::Mutex::new(std::collections::HashMap::new());
    let translation_receipts = std::sync::Mutex::new(std::collections::HashMap::new());
    let translation_starts = std::sync::Mutex::new(std::collections::HashMap::new());
    let conditional_pairs =
        std::sync::Mutex::new(crate::conditional_metadata::replay::Pairs::default());
    let stats = replay_projection_checked(
        pool,
        REBUILD_LOCK_KEY,
        &["DELETE FROM station_claim_receipts", "DELETE FROM resource_stock_obligations", "DELETE FROM resource_identity_bindings", "DELETE FROM step_resource_allocations", "DELETE FROM step_resource_claims", "DELETE FROM steps", "DELETE FROM jobs"],
        "kind LIKE 'jobs.job.%' OR kind LIKE 'jobs.step.%' OR kind IN ('jobs.pool.published', 'jobs.station.claimed', 'jobs.station.resource_refused', 'jobs.station.pull_empty', 'jobs.station.selection_evidence', 'jobs.metadata.conditionally_merged') OR kind LIKE 'jobs.yard.move.%'",
        async |_, events| {
            *resource_ledger.lock().map_err(|_|"resource ledger unavailable")?=crate::flow_resources_replay::reconstruct(events)?;
            *conditional_pairs.lock().map_err(|_|"conditional pair index unavailable")?=
                crate::conditional_metadata::replay::Pairs::read(events)?;
            let checked_translations=crate::packet_translation::command::replay::read(events)?;
            let mut starts=std::collections::HashMap::new();
            for (marker,receipt) in &checked_translations {
                let first=receipt.first_source_event().ok_or("translation lacks its first source fact")?;
                if starts.insert(first,*marker).is_some(){return Err("source fact belongs to multiple original translations".into());}
            }
            *translation_starts.lock().map_err(|_|"translation start index unavailable")?=starts;
            *translation_receipts.lock().map_err(|_|"translation receipt index unavailable")?=checked_translations;
            let artifacts = crate::selection_evidence::reconstruct(events).map_err(|error| error.to_string())?;
            *conserved.lock().map_err(|_| "selection evidence unavailable")? = artifacts.into_iter()
                .filter(|event| event.payload.get("receipt_manifest").is_some())
                .map(|event| event.payload["receipt_json"].as_str()
                    .map(|text|(event.event_id,text.to_owned())).ok_or_else(||"reconstructed selection artifact missing".to_owned()))
                .collect::<Result<std::collections::HashMap<_, _>,String>>()?;
            Ok(())
        },
        async |conn, ev| {
            match ev.kind.as_str() {
                crate::flow_resources::RESERVED | crate::flow_resources::RELEASED | crate::resource_leases::IDENTITY_BOUND | crate::resource_leases::LEASE_EXPIRED | crate::resource_leases::LEASE_RENEWED | crate::resource_leases::STOCK_RETURNED => {
                    let entry=resource_ledger.lock().map_err(|_|"resource ledger unavailable")?.get(&ev.event_id).cloned().ok_or("resource fact was not prevalidated")?;
                    crate::flow_resources_replay::restore_flow_ledger_in_tx(&mut *conn,&entry).await?;
                    Ok(Applied::Yes)
                }
                // THE RETIRED MOVE-CORRECTION LEDGER (backlog a9c424ee):
                // its routes, code and two tables are deleted, and its
                // events stay in the immutable log and declared in
                // `event_kinds`. Read and skipped, never applied — and
                // named here so they never reach the unknown-kind arm.
                "jobs.yard.move.diagnosed"
                | "jobs.yard.move.corrected"
                | "jobs.yard.move.withdrawn"
                | "jobs.yard.move.admission-observed" => Ok(Applied::Skipped),

                crate::events::STATION_CLAIMED | crate::events::STATION_RESOURCE_REFUSED => {
                    let receipt_json = if ev.payload.get("receipt_manifest").is_some() {
                        conserved.lock().map_err(|_| "selection evidence unavailable")?.get(&ev.event_id).cloned()
                    } else { ev.payload.get("receipt_json").and_then(serde_json::Value::as_str).map(str::to_owned) }
                        .ok_or("station claim lacks its exact server JSON")?;
                    let (mut step, request_id) = crate::state_receipt::station_claim(&ev, &receipt_json)?;
                    let stored: Option<String> = sqlx::query_scalar("SELECT receipt FROM station_claim_receipts WHERE request_id = $1").bind(request_id).fetch_optional(&mut *conn).await.map_err(|error| error.to_string())?;
                    if stored.as_ref().is_some_and(|stored| stored != &receipt_json) {
                        return Err("audit replay attempts to replace a station selection receipt".into());
                    }
                    keep_the_voids(&mut *conn, &mut step).await.map_err(|error| error.to_string())?;
                    let inserted = upsert_step(&mut *conn, &step, ev.ts).await.map_err(|error| error.to_string())?;
                    sqlx::query("INSERT INTO station_claim_receipts (request_id, receipt) VALUES ($1, $2) ON CONFLICT (request_id) DO NOTHING").bind(request_id).bind(receipt_json).execute(&mut *conn).await.map_err(|error| error.to_string())?;
                    if inserted { report.steps_inserted += 1; } else { report.steps_updated += 1; }
                    Ok(Applied::Yes)
                }
                // An Empty pull's original (design ecc45bb1 Q1, item
                // 2ae53ee2): no step moved, so only the receipt is restored,
                // byte for byte, and a different one already stored under
                // the request is refused as a claim's is.
                crate::events::STATION_PULL_EMPTY => {
                    let receipt_json = ev.payload.get("receipt_json").and_then(serde_json::Value::as_str)
                        .ok_or("an empty pull lacks its exact server JSON")?.to_owned();
                    let receipt = crate::station_claim::SelectionReceipt::from_json(receipt_json.clone()).map_err(|error| error.to_string())?;
                    if !receipt.is_empty_pull() { return Err("an empty pull's receipt is not an Empty original".into()); }
                    let request_id = receipt.get("request_id").and_then(serde_json::Value::as_str)
                        .and_then(|raw| uuid::Uuid::parse_str(raw).ok()).ok_or("an empty pull's receipt names no request")?;
                    let stored: Option<String> = sqlx::query_scalar("SELECT receipt FROM station_claim_receipts WHERE request_id = $1").bind(request_id).fetch_optional(&mut *conn).await.map_err(|error| error.to_string())?;
                    if stored.as_ref().is_some_and(|stored| stored != &receipt_json) {
                        return Err("audit replay attempts to replace a station selection receipt".into());
                    }
                    sqlx::query("INSERT INTO station_claim_receipts (request_id, receipt) VALUES ($1, $2) ON CONFLICT (request_id) DO NOTHING").bind(request_id).bind(receipt_json).execute(&mut *conn).await.map_err(|error| error.to_string())?;
                    Ok(Applied::Yes)
                }
                crate::events::STEP_FIRST_RECORDED => {
                    let (mut step, record) = crate::state_receipt::first_record(&ev)?;
                    keep_the_voids(&mut *conn, &mut step).await.map_err(|e| e.to_string())?;
                    let inserted = upsert_step(&mut *conn, &step, ev.ts).await.map_err(|e| e.to_string())?;
                    let receipt = serde_json::to_string(&record).map_err(|e| e.to_string())?;
                    let stored: Option<String> = sqlx::query_scalar("SELECT receipt FROM step_first_records WHERE step_id=$1 AND key=$2")
                        .bind(*step.id.inner().as_uuid()).bind(&record.key).fetch_optional(&mut *conn).await.map_err(|e| e.to_string())?;
                    if stored.as_ref().is_some_and(|stored| stored != &receipt) { return Err("audit replay attempts to replace an immutable first receipt".into()); }
                    sqlx::query("INSERT INTO step_first_records (step_id,key,receipt) VALUES ($1,$2,$3) ON CONFLICT (step_id,key) DO NOTHING")
                        .bind(*step.id.inner().as_uuid()).bind(&record.key).bind(receipt)
                        .execute(&mut *conn).await.map_err(|e| e.to_string())?;
                    if inserted { report.steps_inserted += 1; } else { report.steps_updated += 1; }
                    Ok(Applied::Yes)
                }
                crate::packet_translation::command::LINK_EVENT => Ok(Applied::Skipped),
                crate::packet_translation::command::EVENT => {
                    let receipt = translation_receipts.lock().map_err(|_|"translation receipt index unavailable")?
                        .get(&ev.event_id).cloned().ok_or("translation receipt was not prevalidated")?;
                    let body=serde_json::to_string(&receipt).map_err(|e|e.to_string())?;
                    let prior:Option<String>=sqlx::query_scalar("SELECT receipt FROM packet_translation_receipts WHERE source_id=$1 AND actor=$2 AND command_id=$3")
                        .bind(*receipt.source.id.inner().as_uuid()).bind(&receipt.actor).bind(receipt.command.idempotency_key)
                        .fetch_optional(&mut *conn).await.map_err(|e|e.to_string())?;
                    if prior.as_ref().is_some_and(|prior|prior!=&body){return Err("translation receipt changed during replay".into());}
                    sqlx::query("INSERT INTO packet_translation_receipts(source_id,actor,command_id,receipt) VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING")
                        .bind(*receipt.source.id.inner().as_uuid()).bind(&receipt.actor).bind(receipt.command.idempotency_key).bind(body)
                        .execute(&mut *conn).await.map_err(|e|e.to_string())?;
                    Ok(Applied::Yes)
                }
                "jobs.metadata.conditionally_merged" => {
                    let receipt: crate::conditional_metadata::Receipt = serde_json::from_value(ev.payload.clone()).map_err(|e| e.to_string())?;
                    let verified=conditional_pairs.lock().map_err(|_|"conditional pair index unavailable")?
                        .marker(ev.event_id).cloned().ok_or("conditional receipt was not prevalidated")?;
                    if receipt!=verified{return Err("conditional receipt differs from its checked pair".into());}
                    receipt.command.validate().map_err(str::to_owned)?;
                    if !matches!(receipt.contract_version,1|2) || receipt.job_id!=receipt.job.id || receipt.event_id.is_nil()
                        || receipt.applied_at.timestamp_micros()!=ev.ts.timestamp_micros()
                        || ev.payload.get("_actor").and_then(serde_json::Value::as_str)!=Some(receipt.actor.as_str()) {
                        return Err("conditional receipt disagrees with its immutable event identity, actor or timestamp".into());
                    }
                    // event_id names the sibling state event, recorded in
                    // the same transaction. Verify its whole post-state;
                    // neither matching labels nor a receipt-shaped blob
                    // can manufacture a transaction result on replay.
                    let state:Option<(String,chrono::DateTime<chrono::Utc>,serde_json::Value)>=sqlx::query_as("SELECT kind,timestamp,payload FROM audit_log WHERE event_id=$1")
                        .bind(receipt.event_id).fetch_optional(&mut *conn).await.map_err(|error|error.to_string())?;
                    let Some((kind,at,payload))=state else{return Err("conditional receipt lacks its immutable post-state event".into());};
                    let recorded:Job=serde_json::from_value(payload.clone()).map_err(|error|error.to_string())?;
                    if kind!=crate::events::JOB_UPDATED || at.timestamp_micros()!=receipt.applied_at.timestamp_micros()
                        || payload.get("_actor").and_then(serde_json::Value::as_str)!=Some(receipt.actor.as_str())
                        || recorded!=receipt.job {
                        return Err("conditional receipt disagrees with its complete post-state event".into());
                    }
                    let body = serde_json::to_string(&receipt).map_err(|e| e.to_string())?;
                    let prior: Option<String> = sqlx::query_scalar("SELECT receipt FROM job_metadata_receipts WHERE job_id=$1 AND actor=$2 AND command_id=$3")
                        .bind(*receipt.job_id.inner().as_uuid()).bind(&receipt.actor).bind(receipt.command.idempotency_key)
                        .fetch_optional(&mut *conn).await.map_err(|e| e.to_string())?;
                    if prior.as_ref().is_some_and(|prior| prior != &body) { return Err("conditional receipt changed during replay".into()); }
                    sqlx::query("INSERT INTO job_metadata_receipts (job_id,actor,command_id,receipt) VALUES ($1,$2,$3,$4) ON CONFLICT DO NOTHING")
                        .bind(*receipt.job_id.inner().as_uuid()).bind(&receipt.actor).bind(receipt.command.idempotency_key).bind(body)
                        .execute(&mut *conn).await.map_err(|e| e.to_string())?;
                    Ok(Applied::Yes)
                }
                // A close too large to carry its row, carried as a delta
                // and the row's digest (backlog b96df4f8).
                crate::events::JOB_CLOSED_OVER_BOUND => {
                    if !apply_bounded_close(&mut *conn, &ev).await? {
                        report.bounded_closes_unreproduced += 1;
                    }
                    report.jobs_updated += 1;
                    Ok(Applied::Yes)
                }
                // The repair door's shrunken row, its moved keys checked
                // against the originals they replaced (backlog 4f8783fb).
                crate::events::JOB_EVIDENCE_EXTERNALISED => {
                    match apply_externalisation(&mut *conn, &ev, store).await? {
                        Externalisation::Verified => {}
                        Externalisation::Unverified => report.externalisations_unverified += 1,
                        Externalisation::Unread => report.externalisations_unread += 1,
                    }
                    report.jobs_updated += 1;
                    Ok(Applied::Yes)
                }
                "jobs.job.created" | "jobs.job.updated" => {
                    let job: Job = match serde_json::from_value(ev.payload.clone()) {
                        Ok(j) => j,
                        Err(e) => {
                            if ev.payload.get(crate::conditional_metadata::RECEIPT_LINK).is_some()
                                || ev.payload.pointer("/metadata/_guarded_metadata").is_some() {
                                return Err(format!("malformed protected Job state: {e}"));
                            }
                            warn!(
                                event_id = ev.audit_id,
                                kind = %ev.kind,
                                error = %e,
                                "skipping event with payload that doesn't deserialize as a Job (likely a pre-enrichment marker)"
                            );
                            return Ok(Applied::Skipped);
                        }
                    };
                    let conditional=conditional_pairs.lock().map_err(|_|"conditional pair index unavailable")?
                        .state(ev.event_id).cloned();
                    if let Some(receipt)=conditional.as_ref(){
                        let before=crate::postgres::get_job_on(&mut *conn,&job.id).await
                            .map_err(|error|error.to_string())?.ok_or("conditional state lacks its preceding Job")?;
                        let schema:Option<serde_json::Value>=if receipt.command.guarded_keys.is_empty() && receipt.command.immutable_keys.is_empty(){None}else{
                            sqlx::query_scalar("SELECT metadata_schema FROM workflows WHERE kind=$1 AND version=$2 AND status IN ('active','retired')")
                                .bind(&before.kind).bind(before.workflow_version).fetch_optional(&mut *conn).await.map_err(|error|error.to_string())?
                        };
                        conditional_pairs.lock().map_err(|_|"conditional pair index unavailable")?
                            .next(ev.event_id,&before,schema.as_ref())?.ok_or("conditional state pair disappeared")?;
                    }
                    // `_partition` on the create event is where a
                    // Job's origin lives in the log — with the older
                    // `_simulated` bool as the fallback for events that
                    // predate it (packet 508cc38c). Read it here so a
                    // replay reproduces the same value the live write
                    // set — otherwise a rebuild would quietly turn the
                    // whole simulated company (or the shadow lane) real.
                    let partition = Partition::from_event_payload(&ev.payload);
                    let inserted_now = upsert_job(&mut *conn, &job, ev.ts, partition, conditional.as_ref().map(|receipt|&receipt.command))
                        .await
                        .map_err(|e| e.to_string())?;
                    if inserted_now {
                        report.jobs_inserted += 1;
                    } else {
                        report.jobs_updated += 1;
                    }
                    Ok(Applied::Yes)
                }
                "jobs.step.created" | "jobs.step.updated" => {
                    let start=translation_starts.lock().map_err(|_|"translation start index unavailable")?.get(&ev.event_id).copied();
                    let receipt=match start {
                        Some(marker)=>Some(translation_receipts.lock().map_err(|_|"translation receipt index unavailable")?
                            .get(&marker).cloned().ok_or("translation start lost its original receipt")?),
                        None=>None,
                    };
                    if let Some(receipt)=receipt {
                        let before=crate::postgres::get_job_on(&mut *conn,&receipt.source_before.id).await
                            .map_err(|e|e.to_string())?.ok_or("translation lacks its preceding source projection")?;
                        let mut rows=crate::postgres::steps_for_jobs_on(&mut *conn,&[before.id]).await.map_err(|e|e.to_string())?;
                        let mut retained:Vec<_>=receipt.steps_before.iter().map(|row|row.step.clone()).collect();
                        rows.sort_by_key(|row|row.id.to_string());retained.sort_by_key(|row|row.id.to_string());
                        if before!=receipt.source_before || rows!=retained {
                            return Err("translation original preimage differs from its actual preceding source/step projection".into());
                        }
                    }
                    let step: Step = match serde_json::from_value(ev.payload.clone()) {
                        Ok(s) => s,
                        Err(e) => {
                            warn!(
                                event_id = ev.audit_id,
                                kind = %ev.kind,
                                error = %e,
                                "skipping event with payload that doesn't deserialize as a Step"
                            );
                            return Ok(Applied::Skipped);
                        }
                    };
                    let mut step = step;
                    keep_the_voids(&mut *conn, &mut step)
                        .await
                        .map_err(|e| e.to_string())?;
                    let inserted_now = upsert_step(&mut *conn, &step, ev.ts)
                        .await
                        .map_err(|e| e.to_string())?;
                    if let Some(waiting) = uncarried.get_mut(&step.id.to_string()) {
                        waiting.retain(|m| !m.carried_by(&step.sign_offs));
                    }
                    if inserted_now {
                        report.steps_inserted += 1;
                    } else {
                        report.steps_updated += 1;
                    }
                    Ok(Applied::Yes)
                }
                crate::events::STEP_STAMPS_INVALIDATED => {
                    let voided = apply_invalidation(&mut *conn, &ev)
                        .await
                        .map_err(|e| e.to_string())?;
                    report.stamps_voided += voided;
                    Ok(Applied::Yes)
                }
                // A marker, and the stamp it announces rides a state
                // event: the append's own STEP_UPDATED, recorded first
                // since backlog f146a13a, or an edit's after it. Nothing
                // is applied from the marker — it carries no
                // `stamped_at` — but one whose stamp no state event ever
                // carries is counted at the end, never passed in silence.
                crate::events::STEP_SIGNED_OFF => {
                    let mut marker: SignedOff = match serde_json::from_value(ev.payload.clone()) {
                        Ok(m) => m,
                        // Counted, not skipped (backlog 25590ca4): the
                        // marker says a stamp was made and cannot say
                        // which, so no row can be shown to carry it.
                        Err(e) => {
                            warn!(
                                event_id = ev.audit_id,
                                error = %e,
                                "signed_off marker names no stamp; counted as unreproduced"
                            );
                            unparseable += 1;
                            return Ok(Applied::Skipped);
                        }
                    };
                    marker.audit_id = ev.audit_id;
                    let earlier = seen.entry(marker.step_id.clone()).or_default();
                    marker.ordinal =
                        1 + earlier.iter().filter(|m| m.same_identity(&marker)).count();
                    earlier.push(marker.clone());
                    let on_row = stored_stamps(&mut *conn, &marker.step_id)
                        .await
                        .map_err(|e| e.to_string())?
                        .unwrap_or_default();
                    if !marker.carried_by(&on_row) {
                        uncarried
                            .entry(marker.step_id.clone())
                            .or_default()
                            .push(marker);
                    }
                    Ok(Applied::Skipped)
                }
                // Marker events — the sibling state event already carried
                // full row state. Counted as skipped; not anomalous.
                "jobs.job.status_changed"
                | "jobs.job.closed"
                | "jobs.step.completed"
                // A correction's row rides its sibling JOB_UPDATED
                // (design 4105b020); it fell to the unknown-kind arm and
                // warned once per correction on every replay.
                | "jobs.step.corrected"
                // A classification's row rides its sibling JOB_UPDATED
                // the same way (design e72dc7c9).
                | "jobs.job.input_classified"
                // A re-pin's rows ride its sibling JOB_UPDATED /
                // STEP_UPDATED / STEP_CREATED (design 7cf202a9).
                | "jobs.job.repinned"
                // Frame history is projected from its own events by
                // station_frames::replay. This rebuild owns job and step rows.
                | crate::events::STATION_FRAME_PUSHED
                | crate::events::STATION_FRAME_POPPED => Ok(Applied::Skipped),
                other => {
                    warn!(event_id = ev.audit_id, kind = %other, "unknown jobs.* event kind; skipping");
                    Ok(Applied::Skipped)
                }
            }
        },
    )
    .await
    .map_err(RebuildError::Storage)?;

    for marker in uncarried.values().flatten() {
        warn!(
            event_id = marker.audit_id,
            step_id = %marker.step_id,
            role = %marker.role,
            authority_id = %marker.authority_id,
            "a sign-off stamp no state event carries: its marker records no stamped_at, so the rebuilt row lacks it"
        );
        report.sign_offs_unreproduced += 1;
    }
    report.sign_offs_unreproduced += unparseable;
    report.events_processed = stats.processed;
    report.events_skipped = stats.skipped;
    Ok(report)
}

/// Replay a close staged as [`crate::packet_budget::BoundedClose`]
/// (backlog b96df4f8): the close's one UPDATE — status, `closed_on`, its
/// owned keys merged over the metadata as the row stands, the scratch keys
/// it purged removed (backlog 4f8783fb) — applied to the row the earlier
/// state events built, then the result checked against the digest the
/// live close recorded. Answers whether the replayed row hashes to that
/// digest.
///
/// A payload that does not parse, or a close of a row no earlier event
/// built, is an `Err`: nothing can be applied, and the rebuild's
/// transaction rolls back rather than keep a row without its close. A
/// DIGEST that disagrees is `Ok(false)` — the close is applied, warned
/// by name and counted in [`RebuildReport::bounded_closes_unreproduced`],
/// the way an unreproduced sign-off is: the log cannot change, so a stop
/// here would end every later rebuild over one packet.
async fn apply_bounded_close(
    conn: &mut sqlx::PgConnection,
    ev: &boss_events::replay::ReplayEvent,
) -> Result<bool, String> {
    let close: crate::packet_budget::BoundedClose = serde_json::from_value(ev.payload.clone())
        .map_err(|e| format!("a bounded close whose payload does not parse: {e}"))?;
    let updated = sqlx::query(
        "UPDATE jobs SET status = $2, closed_on = $3, \
         metadata = ((CASE WHEN jsonb_typeof(metadata) = 'object' \
                           THEN metadata ELSE '{}'::jsonb END) || $4::jsonb) - $6::text[], \
         updated_at = $5 \
         WHERE id = $1",
    )
    .bind(*close.id.inner().as_uuid())
    .bind(crate::postgres::job_status_str(close.status))
    .bind(close.closed_on)
    .bind(serde_json::Value::Object(close.merged.clone()))
    .bind(ev.ts)
    .bind(&close.purged)
    .execute(&mut *conn)
    .await
    .map_err(|e| e.to_string())?;
    if updated.rows_affected() != 1 {
        return Err(format!(
            "the bounded close of job {} names a row no earlier state event built",
            close.id
        ));
    }
    let job = crate::postgres::get_job_on(&mut *conn, &close.id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("job {} vanished under its bounded close", close.id))?;
    let (sha, bytes) = crate::packet_budget::row_digest(&job);
    let reproduced = sha == close.row_sha256 && bytes == close.row_bytes;
    if !reproduced {
        warn!(
            event_id = ev.audit_id,
            job_id = %close.id,
            recorded_sha256 = %close.row_sha256,
            recorded_bytes = close.row_bytes,
            replayed_sha256 = %sha,
            replayed_bytes = bytes,
            "a bounded close whose replayed row does not hash to the row the live close left"
        );
    }
    Ok(reproduced)
}

/// Replay a [`crate::events::JOB_EVIDENCE_EXTERNALISED`] (backlog
/// 4f8783fb, design 6ab85352 point 5): its row upserted as a
/// `jobs.job.updated` row is, after the replay judge has compared it
/// with the row the earlier state events built. Answers whether the
/// event kept its originals and changed only the named metadata keys.
///
/// A payload that is not a Job, or an externalisation of a row no
/// earlier event built, is an `Err`: there is nothing to judge it
/// against, and the rebuild's transaction rolls back. A judgement that
/// fails is [`Externalisation::Unverified`] — applied, warned by name
/// and counted in [`RebuildReport::externalisations_unverified`], as a
/// bounded close whose digest disagrees is: the log cannot change, and
/// the originals stay in the earlier state events. One that holds is
/// then read back from `store` ([`crate::externalise::read_back`],
/// backlog 065b9d3c): a file the store refutes is Unverified the same
/// way, and one nobody could read is [`Externalisation::Unread`].
async fn apply_externalisation(
    conn: &mut sqlx::PgConnection,
    ev: &boss_events::replay::ReplayEvent,
    store: Option<&dyn EvidenceStore>,
) -> Result<Externalisation, String> {
    let job: Job = serde_json::from_value(ev.payload.clone())
        .map_err(|e| format!("an evidence externalisation whose row does not parse: {e}"))?;
    let before = crate::postgres::get_job_on(&mut *conn, &job.id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| {
            format!(
                "the evidence externalisation of job {} names a row no earlier state event built",
                job.id
            )
        })?;
    let judged = crate::externalise::moved_keys(&ev.payload).and_then(|moved| {
        crate::externalise::judge_replayed_job(before, &job, &moved).map(|()| moved)
    });
    let found = match &judged {
        Err(disagreement) => {
            warn!(
                event_id = ev.audit_id,
                job_id = %job.id,
                error = %disagreement,
                "an evidence externalisation that did not verify against the previous Job row"
            );
            Externalisation::Unverified
        }
        Ok(moved) => match crate::externalise::read_back(store, &job.metadata, moved).await {
            ReadBack::Read => Externalisation::Verified,
            ReadBack::Refuted(disagreement) => {
                warn!(
                    event_id = ev.audit_id,
                    job_id = %job.id,
                    error = %disagreement,
                    "an evidence externalisation whose file the store does not stand behind"
                );
                Externalisation::Unverified
            }
            ReadBack::Unknown(why) => {
                warn!(
                    event_id = ev.audit_id,
                    job_id = %job.id,
                    why = %why,
                    "an evidence externalisation whose files this replay did not read: unknown, not verified"
                );
                Externalisation::Unread
            }
        },
    };
    let partition = Partition::from_event_payload(&ev.payload);
    upsert_job(&mut *conn, &job, ev.ts, partition, None)
        .await
        .map_err(|e| e.to_string())?;
    Ok(found)
}

/// What the replay of one evidence externalisation established.
enum Externalisation {
    /// Judged against the log and every moved file read back equal.
    Verified,
    /// The log or the store refutes it.
    Unverified,
    /// Judged against the log; its files were not read.
    Unread,
}

/// Upsert a Job row, stamping `created_at` (only on insert) and
/// `updated_at` from the audit_log event timestamp. Returns
/// `true` if the row was inserted (new), `false` if updated.
/// `partition` (and its derived `simulated` bool — both columns are
/// written, expand/contract per 20260915221611) is written on INSERT
/// and deliberately absent from the DO UPDATE list: a Job's origin is
/// decided when it is created and never revisited, so a later
/// `jobs.job.updated` must not be able to move it. The storage
/// enforces the immutability rather than trusting every caller to.
/// `opened_at` (backlog 6c2eba00) rides with it, for the same reason
/// and on the same terms.
async fn upsert_job(
    conn: &mut sqlx::PgConnection,
    job: &Job,
    ts: DateTime<Utc>,
    partition: Partition,
    conditional: Option<&crate::conditional_metadata::Command>,
) -> Result<bool, RebuildError> {
    let before: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT metadata FROM jobs WHERE id=$1")
            .bind(*job.id.inner().as_uuid())
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| RebuildError::Storage(e.to_string()))?;
    crate::metadata_immutability::preserve_replayed(
        &before.unwrap_or(serde_json::Value::Null),
        &job.metadata,
        conditional,
    )
    .map_err(RebuildError::Storage)?;
    let (subj_kind, subj_ref) = subject_parts(&job.subject);
    // The admission instant, derived from the log rather than invented
    // (backlog 6c2eba00, design f2cdff23 question `backfill`): the
    // payload's own stamp for a packet admitted after the field
    // existed, and the create event's recorded instant for one filed
    // before it — which is the same derivation the migration's
    // back-fill applies, so a full replay reproduces the columns it
    // wrote rather than drifting from them. A packet whose create
    // event is not in the log has no row here to fill.
    let opened_at = job.opened_at.unwrap_or(ts);
    let result = sqlx::query(
        r#"
        INSERT INTO jobs (id, kind, subject_kind, subject_id, title, owner_id,
                          status, priority, opened_on, opened_at, due_on, closed_on, metadata, tags,
                          workflow_version, created_at, updated_at, partition, simulated,
                          priority_number)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $16, $17, $18,
                $19)
        ON CONFLICT (id) DO UPDATE SET
            kind = EXCLUDED.kind,
            workflow_version = EXCLUDED.workflow_version,
            subject_kind = EXCLUDED.subject_kind,
            subject_id = EXCLUDED.subject_id,
            title = EXCLUDED.title,
            owner_id = EXCLUDED.owner_id,
            status = EXCLUDED.status,
            priority = EXCLUDED.priority,
            priority_number = EXCLUDED.priority_number,
            opened_on = EXCLUDED.opened_on,
            due_on = EXCLUDED.due_on,
            closed_on = EXCLUDED.closed_on,
            metadata = EXCLUDED.metadata,
            tags = EXCLUDED.tags,
            updated_at = EXCLUDED.updated_at
        RETURNING (xmax = 0) AS inserted
        "#,
    )
    .bind(*job.id.inner().as_uuid())
    .bind(&job.kind)
    .bind(subj_kind)
    .bind(subj_ref)
    .bind(&job.title)
    .bind(&job.owner_id)
    .bind(job_status_str(job.status))
    .bind(priority_str(job.priority))
    .bind(job.opened_on)
    .bind(opened_at)
    .bind(job.due_on)
    .bind(job.closed_on)
    .bind(&job.metadata)
    .bind(&job.tags)
    .bind(job.workflow_version)
    .bind(ts)
    .bind(partition.as_str())
    .bind(partition.fails_closed())
    // The number itself (backlog 9ca42fe5, the writers car): a replayed
    // High 500 stored as its word alone would rebuild as 200.
    .bind(priority_number(job.priority))
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| RebuildError::Storage(e.to_string()))?;
    use sqlx::Row;
    Ok(result.get::<bool, _>("inserted"))
}

/// The row's stamps as the replay has built them so far, or `None`
/// when the replay has not written the row yet.
///
/// FAILS CLOSED on stamps it cannot read (backlog 4174c4a9, the review
/// of car e1a62aa5). It answered an empty list, and both readers then
/// carried no void: the upsert let a dead stamp in its payload revive,
/// and an invalidation voided nothing — a rebuild that differs from the
/// live row, silently. The replay wrote this row itself from a payload
/// that parsed, so an unreadable one is a defect to stop on, and the
/// rebuild's transaction rolls back rather than keep a guess.
async fn stored_stamps(
    conn: &mut sqlx::PgConnection,
    id: &str,
) -> Result<Option<Vec<SignOffStamp>>, RebuildError> {
    let row: Option<(serde_json::Value,)> =
        sqlx::query_as("SELECT sign_offs FROM steps WHERE id = $1::uuid")
            .bind(id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| RebuildError::Storage(e.to_string()))?;
    row.map(|(sign_offs,)| {
        serde_json::from_value(sign_offs).map_err(|e| {
            RebuildError::Storage(format!(
                "step {id}: the replayed sign_offs do not parse as stamps: {e}"
            ))
        })
    })
    .transpose()
}

/// A VOID IS PERMANENT (design 87329a13), in the replay as at the live
/// write. A state event carries the whole Step, stamps included, and
/// every one written before voids existed carries a dead stamp alive;
/// replayed verbatim after the invalidation that killed it, it would
/// bring the stamp back. The row's voids land on the payload's copies
/// of the same stamps before the upsert — only a void crosses.
async fn keep_the_voids(
    conn: &mut sqlx::PgConnection,
    step: &mut Step,
) -> Result<(), RebuildError> {
    if step.sign_offs.is_empty() {
        return Ok(());
    }
    if let Some(stored) = stored_stamps(conn, &step.id.to_string()).await? {
        step.apply_voids(&stored);
    }
    Ok(())
}

/// Apply one `jobs.step.stamps_invalidated` to the row it names, and
/// answer how many stamps it voided. The event lists the stamps it
/// voided (`voided`), and exactly those are marked dead, as the edit
/// marked them. An event written before the list existed says only that
/// the step's shape moved; every stamp alive on the row at that point
/// was left stale by that edit, so every one dies, dated by the event
/// and naming it — the same derivation the backfill migration
/// (20260925145943) applies to the rows already written.
async fn apply_invalidation(
    conn: &mut sqlx::PgConnection,
    ev: &boss_events::replay::ReplayEvent,
) -> Result<u64, RebuildError> {
    let Some(step_id) = ev.payload.get("step_id").and_then(|v| v.as_str()) else {
        warn!(
            event_id = ev.audit_id,
            "stamps_invalidated without a step_id; skipping"
        );
        return Ok(0);
    };
    let Some(mut stamps) = stored_stamps(conn, step_id).await? else {
        warn!(
            event_id = ev.audit_id,
            step_id, "stamps_invalidated for a step the replay has not written; skipping"
        );
        return Ok(0);
    };
    let before = stamps.clone();
    // A list that does not parse is read as no list (backlog 4174c4a9):
    // it used to void NOTHING, leaving alive a stamp the live edit had
    // killed. Every live-side void kills every stamp alive on the row at
    // that write (`Step::void_stamps_if_moved`), so the legacy reading
    // reproduces it, and a stamp is never left alive by a bad payload.
    let listed = ev.payload.get("voided").and_then(|listed| {
        serde_json::from_value::<Vec<SignOffStamp>>(listed.clone())
            .map_err(|e| {
                warn!(
                    event_id = ev.audit_id,
                    step_id,
                    error = %e,
                    "stamps_invalidated lists stamps that do not parse; voiding every stamp alive on the row"
                );
            })
            .ok()
    });
    match listed {
        Some(listed) => {
            boss_core::job::apply_voids(&mut stamps, &listed);
        }
        None => {
            for st in stamps.iter_mut().filter(|st| st.voided_at.is_none()) {
                st.voided_at = Some(ev.ts);
                st.voided_by_event = Some(ev.event_id);
            }
        }
    }
    let voided = stamps
        .iter()
        .zip(&before)
        .filter(|(now, was)| now.voided_at.is_some() && was.voided_at.is_none())
        .count() as u64;
    if voided > 0 {
        let written =
            serde_json::to_value(&stamps).map_err(|e| RebuildError::Storage(e.to_string()))?;
        sqlx::query("UPDATE steps SET sign_offs = $2 WHERE id = $1::uuid")
            .bind(step_id)
            .bind(written)
            .execute(&mut *conn)
            .await
            .map_err(|e| RebuildError::Storage(e.to_string()))?;
    }
    Ok(voided)
}

/// Upsert a Step row. Same timestamp-stamping shape as `upsert_job`.
async fn upsert_step(
    conn: &mut sqlx::PgConnection,
    step: &Step,
    ts: DateTime<Utc>,
) -> Result<bool, RebuildError> {
    crate::postgres::preserve_first_records(&mut *conn, &step.id, &step.metadata)
        .await
        .map_err(|e| RebuildError::Storage(e.to_string()))?;
    let result = sqlx::query(
        r#"
        INSERT INTO steps (id, job_id, kind, title, spec_slug, assignee_id, status, sort_order,
                           blocked_by, sign_offs_required, assurance_required, sign_offs, fields,
                           completed_on, metadata, notes, step_plugin_version,
                           embedded_job, created_at, updated_at, became_ready_at,
                           completed_by, completed_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $19,
                CASE WHEN $7 = 'ready' THEN $19 END, $20, $21)
        ON CONFLICT (id) DO UPDATE SET
            job_id = EXCLUDED.job_id,
            kind = EXCLUDED.kind,
            title = EXCLUDED.title,
            spec_slug = EXCLUDED.spec_slug,
            assignee_id = EXCLUDED.assignee_id,
            status = EXCLUDED.status,
            sort_order = EXCLUDED.sort_order,
            blocked_by = EXCLUDED.blocked_by,
            sign_offs_required = EXCLUDED.sign_offs_required,
            assurance_required = EXCLUDED.assurance_required,
            sign_offs = EXCLUDED.sign_offs,
            fields = EXCLUDED.fields,
            completed_on = EXCLUDED.completed_on,
            metadata = EXCLUDED.metadata,
            notes = EXCLUDED.notes,
            step_plugin_version = EXCLUDED.step_plugin_version,
            embedded_job = EXCLUDED.embedded_job,
            updated_at = EXCLUDED.updated_at,
            -- First event that shows the row in `ready` wins, exactly
            -- as the live UPDATE's COALESCE writes the stamp once at
            -- the flip — replay reproduces `became_ready_at` from the
            -- event-time the log carried all along (2a0b034e). Rows
            -- that PREDATE the column even get it backfilled here,
            -- which is the rebuilder doing its one job: reproducing
            -- truth from the log.
            became_ready_at = COALESCE(steps.became_ready_at, EXCLUDED.became_ready_at),
            -- The completion stamps replay verbatim from the event
            -- that carried them: the STEP_UPDATED payload is the whole
            -- Step, so a rebuild reproduces who and when exactly as the
            -- live write stamped them (c17871fe).
            completed_by = EXCLUDED.completed_by,
            completed_at = EXCLUDED.completed_at
        RETURNING (xmax = 0) AS inserted
        "#,
    )
    .bind(*step.id.inner().as_uuid())
    .bind(*step.job_id.inner().as_uuid())
    .bind(&step.kind)
    .bind(&step.title)
    .bind(&step.spec_slug)
    .bind(&step.assignee_id)
    .bind(step_status_str(step.status))
    .bind(step.sort_order)
    .bind(blocked_by_uuids(&step.blocked_by))
    .bind(serde_json::to_value(&step.sign_offs_required).unwrap_or_default())
    // Same TEXT encoding as the live save path — the omission of
    // this column silently downgraded replayed steps to session
    // assurance (packet d7b8158e).
    .bind(
        step.assurance_required
            .and_then(|a| serde_json::to_value(a).ok())
            .and_then(|v| v.as_str().map(str::to_string)),
    )
    .bind(serde_json::to_value(&step.sign_offs).unwrap_or_default())
    .bind(serde_json::to_value(&step.fields).unwrap_or_default())
    .bind(step.completed_on)
    .bind(&step.metadata)
    .bind(&step.notes)
    .bind(step.step_plugin_version)
    .bind(step.embedded_job.map(|j| *j.inner().as_uuid()))
    .bind(ts)
    .bind(step.completed_by.as_ref().map(ToString::to_string))
    .bind(step.completed_at)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| RebuildError::Storage(e.to_string()))?;
    use sqlx::Row;
    Ok(result.get::<bool, _>("inserted"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// THE OPERATOR'S SUMMARY NAMES EVERY COUNTER (backlog 25590ca4).
    /// `boss-jobs-rebuild` logged six of the eight by hand and left out
    /// the two that say a replay differs from the live rows — a check
    /// nobody reads is a check that is not running.
    #[test]
    fn the_summary_names_every_counter() {
        let report = RebuildReport {
            events_processed: 1,
            events_skipped: 2,
            jobs_inserted: 3,
            jobs_updated: 4,
            steps_inserted: 5,
            steps_updated: 6,
            stamps_voided: 7,
            sign_offs_unreproduced: 8,
            bounded_closes_unreproduced: 9,
            externalisations_unverified: 10,
            externalisations_unread: 11,
        };
        assert_eq!(
            report.to_string(),
            "events_processed=1 events_skipped=2 jobs_inserted=3 jobs_updated=4 \
             steps_inserted=5 steps_updated=6 stamps_voided=7 sign_offs_unreproduced=8 \
             bounded_closes_unreproduced=9 externalisations_unverified=10 \
             externalisations_unread=11"
        );
    }

    fn marker() -> SignedOff {
        SignedOff {
            step_id: "s".into(),
            role: "platform-admin".into(),
            authority_id: "emp-david".into(),
            shape_hash: "h".into(),
            presence_nonce: None,
            audit_id: 0,
            ordinal: 1,
        }
    }

    fn stamp(voided: bool) -> SignOffStamp {
        SignOffStamp {
            authority_id: "emp-david".into(),
            role: "platform-admin".into(),
            stamped_at: Utc::now(),
            shape_hash: "h".into(),
            assurance: boss_core::job::Assurance::Presence,
            presence_nonce: None,
            voided_at: voided.then(Utc::now),
            voided_by_event: None,
        }
    }

    /// A VOIDED STAMP CANNOT MASK A LOST ONE (backlog 25590ca4). A
    /// legacy marker carries no nonce, so a same-shape re-sign by the
    /// same person looks like the stamp an edit killed. Markers match by
    /// COUNT: the second such marker is carried only by a second stamp.
    #[test]
    fn the_nth_marker_needs_the_nth_stamp() {
        let first = marker();
        let second = SignedOff {
            ordinal: 2,
            ..marker()
        };
        let row = [stamp(true)];
        assert!(first.carried_by(&row), "the voided stamp IS the first one");
        assert!(
            !second.carried_by(&row),
            "one stamp on the row cannot carry two markers"
        );
        assert!(second.carried_by(&[stamp(true), stamp(false)]));
    }
}
