//! Postgres adapter for the `JobsRepository` port.

use async_trait::async_trait;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepId, StepStatus, Subject};
use boss_core::partition::Partition;
use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool, Row};

use crate::port::{
    Admission, AssignmentRow, DepartmentFilter, JobFilter, JobScope, JobsError, JobsRepository,
    JudgedOn, StepVersion, While, spent_nonce, validate_job_list_request,
};

pub struct PgJobs {
    pool: PgPool,
    native_selection: Option<crate::native_selection_store::NativeSelectionStore>,
    /// Connection URL retained alongside the pool so subprocess
    /// helpers (`boss-rebuild-all` for the demo-loop reset) can
    /// reuse it without parsing config or guessing.
    db_url: Option<String>,
    /// NATS URL retained for the same reason: the demo-loop reset
    /// purges the JetStream delivery buffer, and this service reads
    /// its broker address from config (`nats_url`), not from the
    /// environment — so guessing at `BOSS_NATS_URL` would silently
    /// skip the purge on every real deployment.
    nats_url: Option<String>,
    /// What the lease operations (bind, sweep, discharge) spend: production's
    /// 2 s everywhere but [`PgJobs::for_fixture`] (backlog ebbf38c6).
    lease_budget: crate::resource_leases_pg::LeaseBudget,
    /// Every open packet, checked against the database on each read.
    open: crate::open_population::OpenPopulation,
    /// The packets the station flow windows touched, checked the same way.
    windowed: crate::open_population::WindowPopulation,
}

pub(crate) async fn preserve_first_records(
    conn: &mut sqlx::PgConnection,
    id: &StepId,
    metadata: &serde_json::Value,
) -> Result<(), JobsError> {
    let receipts: Vec<String> =
        sqlx::query_scalar("SELECT receipt FROM step_first_records WHERE step_id = $1")
            .bind(*id.inner().as_uuid())
            .fetch_all(&mut *conn)
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
    let records: Vec<crate::first_record::FirstRecord> = receipts
        .iter()
        .map(|receipt| {
            serde_json::from_str(receipt)
                .map_err(|_| JobsError::Storage("invalid first record projection".into()))
        })
        .collect::<Result<_, _>>()?;
    crate::first_record::preserve(records.iter(), metadata)
}

impl PgJobs {
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            native_selection: None,
            db_url: None,
            nats_url: None,
            lease_budget: crate::resource_leases_pg::LeaseBudget::PRODUCTION,
            open: Default::default(),
            windowed: Default::default(),
        }
    }

    /// The adapter a fixture that judges what lease operations WRITE runs
    /// on: bind, sweep and discharge spend the fold fixture's budget from a
    /// clock that has already lost the measured stall, as
    /// `PgClaimsHistory::for_fold_fixture` does, so an answer they give is
    /// theirs and never a loaded gate drive's. Until backlog ebbf38c6 they
    /// took a literal 2 s under every test; every other operation here is
    /// unchanged. `the_lease_fixtures_never_take_the_production_budget`
    /// refuses a lease test built on [`PgJobs::new`].
    #[cfg(feature = "test-support")]
    pub fn for_fixture(pool: PgPool) -> Self {
        Self {
            lease_budget: crate::resource_leases_pg::LeaseBudget::FOLD_FIXTURE,
            ..Self::new(pool)
        }
    }

    /// How often [`JobsRepository::open_packets`] has checked the database,
    /// and how many packets the last check loaded, for a test that holds an
    /// unmoved packet to costing no load.
    #[cfg(feature = "test-support")]
    pub async fn open_packets_checked(&self) -> (usize, usize) {
        self.open.checked().await
    }

    /// How many packets the last [`JobsRepository::station_window_packets`]
    /// loaded.
    #[cfg(feature = "test-support")]
    pub async fn window_packets_loaded(&self) -> usize {
        self.windowed.checked().await.1
    }

    /// How often [`JobsRepository::station_window_packets`] has checked the
    /// database, and how many packets are kept for the next one.
    #[cfg(feature = "test-support")]
    pub async fn window_packets_checked(&self) -> (usize, usize) {
        let (checks, _, kept) = self.windowed.checked().await;
        (checks, kept)
    }

    /// An adapter that lets a window packet go once no read has asked for
    /// it for `unasked`, for a test that cannot wait ten minutes.
    #[cfg(feature = "test-support")]
    pub fn letting_window_packets_go_after(pool: PgPool, unasked: std::time::Duration) -> Self {
        Self {
            windowed: crate::open_population::WindowPopulation::letting_go_after(unasked),
            ..Self::new(pool)
        }
    }

    /// The lease seam itself, for a test that states its own budget and
    /// clock — the refusal a spent production budget gives is judged
    /// through it.
    #[cfg(feature = "test-support")]
    pub fn with_lease_budget(
        self,
        budget: std::time::Duration,
        clock: fn() -> tokio::time::Instant,
    ) -> Self {
        Self {
            lease_budget: crate::resource_leases_pg::LeaseBudget::new(budget, clock),
            ..self
        }
    }

    /// The selector owns this constructor's actual pool/transaction; a second
    /// supplied pool or connection-string equality cannot stand in for it.
    pub fn for_native_selection(
        store: crate::native_selection_store::NativeSelectionStore,
    ) -> Self {
        Self {
            pool: store.pool(),
            native_selection: Some(store),
            db_url: None,
            nats_url: None,
            lease_budget: crate::resource_leases_pg::LeaseBudget::PRODUCTION,
            open: Default::default(),
            windowed: Default::default(),
        }
    }

    /// The one whole-row step write behind both the test-support
    /// `update_step_at` (`read` = `None`, no judgement)
    /// and [`JobsRepository::update_step_if_unchanged_at`] (`read` = the
    /// version the caller's copy was read at). One UPDATE, so the two
    /// doors cannot disagree about anything but the judgement.
    /// `held` is what else must still read so in this transaction: a step
    /// of the same packet that is open, held `FOR SHARE` (backlog
    /// 130ecb26), or the record the write was copied from.
    async fn write_step(
        &self,
        step: &Step,
        read: Option<StepVersion>,
        held: Option<While<'_>>,
        retirement: Option<&crate::changes_alarm_retirement::Retirement>,
        now: chrono::DateTime<chrono::Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        let outcome=async {
        // Take the alarm, car and review locks in the guard's shared
        // sorted order, before the ordinary completion takes its parent.
        if let Some(guard) = retirement
            && (step.status != StepStatus::Completed
                || lock_stale_changes_alarm_in_tx(&mut tx, &step.job_id, &guard.car, &guard.review)
                    .await? != Some(guard.reason))
        {
            return Err(JobsError::StepChanged { id: step.id });
        }
        // Parent before step: whole-job close and re-pin use that order.
        // Reserve the table write modes before either row lock, as native
        // selection fences the same tables in jobs-then-steps order.
        let completion_parent: Option<serde_json::Value> = if matches!(step.status, StepStatus::Completed | StepStatus::Skipped) || matches!(held, Some(While::Judged(_) | While::PacketReads(_))) {
            sqlx::query("LOCK TABLE jobs IN ROW EXCLUSIVE MODE")
                .execute(&mut *tx).await.map_err(|e| JobsError::Storage(e.to_string()))?;
            sqlx::query_scalar("SELECT j.metadata FROM jobs j JOIN steps s ON s.job_id=j.id WHERE s.id=$1 FOR UPDATE OF j")
                .bind(*step.id.inner().as_uuid()).fetch_optional(&mut *tx).await
                .map_err(|e| JobsError::Storage(e.to_string()))?
        } else { None };
        reserve_step_write(&mut tx).await?;
        // THE JUDGEMENT (backlogs e381689d, 6ec22d71), under the row's
        // lock so nothing can land between it and the UPDATE below. The
        // row must still be the version the caller read — `xmin`, moved
        // by every write to it, so ANY column any writer changed
        // refuses: a claim's status and holder erased by an assignment
        // PUT computed before it was exactly what a metadata compare
        // let through. And a terminal row read at that version still
        // refuses a write that would move a column it freezes: the
        // UPDATE's CASEs would keep the row's value while the caller's
        // `jobs.step.updated` recorded the write's, and the rebuild
        // replays the event. Compared on the parsed row — the same
        // parse the caller's copy came from — so no value the parse
        // cannot hold exactly reads as a change.
        //
        // The row is read under its lock on BOTH doors now, because the
        // write carries the caller's voids onto the row's own stamps
        // below (design 87329a13) and must do so against the stamps as
        // they stand, not as the caller read them.
        let row = sqlx::query_as::<_, VersionedStepRow>(&format!(
            "{VERSIONED_STEP_SELECT} WHERE id = $1 FOR UPDATE"
        ))
        .bind(*step.id.inner().as_uuid())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        let Some(row) = row else {
            return Err(JobsError::StepNotFound(step.id));
        };
        let row_version = row.row_version;
        let current = row_to_step(row.step)?;
        if let Some(guard) = retirement
            && (current.job_id != step.job_id
                || current.assignee_id != guard.assignee_id
                || !crate::changes_alarm_retirement::retirement_step(&current))
        {
            return Err(JobsError::StepChanged { id: step.id });
        }
        if !matches!(current.status, StepStatus::Completed | StepStatus::Skipped)
            && matches!(step.status, StepStatus::Completed | StepStatus::Skipped)
        {
            let metadata = completion_parent.as_ref().ok_or(JobsError::NotFound(current.job_id))?;
            if let Err(refused) = crate::recovery_hold::admit_completion(metadata, now) {
                let protocol: Option<sqlx::types::Json<Box<serde_json::value::RawValue>>> = sqlx::query_scalar(
                    "SELECT to_jsonb(w) FROM workflows w JOIN jobs j ON j.kind=w.kind AND j.workflow_version=w.version WHERE j.id=$1"
                ).bind(*current.job_id.inner().as_uuid()).fetch_optional(&mut *tx).await
                    .map_err(|e| JobsError::Storage(e.to_string()))?;
                let protocol = protocol.map(|raw| crate::resource_history::workflow(raw.0.get()))
                    .transpose().map_err(JobsError::Storage)?;
                let rows = sqlx::query_as::<_, VersionedStepRow>(&format!(
                    "{VERSIONED_STEP_SELECT} WHERE job_id=$1 ORDER BY id"
                )).bind(*current.job_id.inner().as_uuid()).fetch_all(&mut *tx).await
                    .map_err(|e| JobsError::Storage(e.to_string()))?;
                let steps = rows.into_iter().map(|row| row_to_step(row.step)).collect::<Result<Vec<_>, _>>()?;
                if !crate::recovery_hold::routes_to_open_work(protocol.as_ref(), &current, step, &steps) {
                    return Err(refused);
                }
            }
        }
        crate::flow_resources::preserve_token(&current.metadata,&step.metadata)?;
        if read.is_some() {
            crate::qualified_slice::preserve(&current.metadata, &step.metadata)?;
        }
        if current.status!=StepStatus::Active && step.status==StepStatus::Active {
            let protocol:Option<sqlx::types::Json<Box<serde_json::value::RawValue>>>=sqlx::query_scalar("SELECT to_jsonb(w) FROM workflows w JOIN jobs j ON j.kind=w.kind AND j.workflow_version=w.version WHERE j.id=$1")
                .bind(*current.job_id.inner().as_uuid()).fetch_optional(&mut *tx).await.map_err(|error|JobsError::Storage(error.to_string()))?;
            let protocol=protocol.map(|raw|crate::resource_history::workflow(raw.0.get())).transpose().map_err(JobsError::Storage)?;
            if protocol.as_ref().and_then(|protocol|protocol.steps.iter().find(|spec|Some(spec.title.as_str())==current.spec_slug.as_deref())).and_then(|spec|spec.resources.as_ref()).is_some_and(|bill|bill.pools().iter().any(|(_,quantity)|quantity.amount().is_ok_and(|amount|!amount.is_zero()))) {
                return Err(JobsError::ResourceRefused(crate::flow_resources::Refusal{pool:"acquisition".into(),reason:"claim-door-required".into(),observed:Vec::new(),kept:None}));
            }
        }
        preserve_first_records(&mut tx, &step.id, &step.metadata).await?;
        if let Some(read) = read {
            if StepVersion::new(row_version) != read {
                return Err(JobsError::StepChanged { id: step.id });
            }
            if matches!(current.status, StepStatus::Completed | StepStatus::Skipped)
                && crate::port::terminal_write_moves_frozen(&current, step)
            {
                return Err(JobsError::TerminalStep {
                    id: step.id,
                    status: step_status_str(current.status).to_string(),
                });
            }
        }
        // THE WATCHED STEP, HELD FOR THIS TRANSACTION (backlog 130ecb26).
        // `FOR SHARE` blocks every UPDATE of that row — a completion, a
        // claim — until this write commits, and a lock wait re-reads the
        // row as committed: so a completion either landed before this
        // judgement (refused here) or lands after this write is on the
        // record. Never the other way round.
        if let Some(While::Open(open)) = held {
            let watched: Option<String> = sqlx::query_scalar(
                "SELECT status FROM steps WHERE id = $1 AND job_id = $2 FOR SHARE",
            )
            .bind(*open.inner().as_uuid())
            .bind(*current.job_id.inner().as_uuid())
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
            let watched = watched
                .map(|s| parse_step_status(&s).ok_or_else(|| step_status_err(&s)))
                .transpose()?;
            crate::while_open::judge(*open, watched)?;
        }
        // THE PACKET KEYS JUDGED, on the row held above (backlog 4d416279).
        if let Some(While::PacketReads(expect)) = held {
            let packet = completion_parent.as_ref().ok_or(JobsError::NotFound(current.job_id))?;
            if !crate::step_metadata_write::metadata_still_reads(packet, expect) {
                return Err(JobsError::JobChanged { id: current.job_id });
            }
        }
        // THE RECORD COPIED FROM, READ AGAIN UNDER THE PACKET'S LOCK. The
        // parent row is held above, so a packet edit, and a completion
        // through this write, either committed before this read or waits.
        if let Some(While::Judged(judged)) = held {
            let packet = get_job_on(&mut *tx, &current.job_id).await?;
            let versions = sqlx::query_as::<_, VersionedStepRow>(&format!(
                "{VERSIONED_STEP_SELECT} WHERE job_id = $1"
            ))
            .bind(*current.job_id.inner().as_uuid())
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?
            .into_iter()
            .map(|row| Ok((row_to_step(row.step)?.id, StepVersion::new(row.row_version))))
            .collect::<Result<_, JobsError>>()?;
            judged.stands(&step.id, packet.as_ref(), &versions)?;
            crate::port::admit_copy(events, &current.metadata)?;
        }
        let result = sqlx::query(
            r#"
            UPDATE steps SET kind = $2,
                -- What was completed stays what was completed (backlog
                -- 42e7c6b9): these three were written with no terminal
                -- CASE, so a bare PUT retitled a completed presence step
                -- after its ceremony and the record showed a passkey
                -- approval of a title no passkey saw. The handler
                -- refuses such a write by name; this keeps a stale
                -- whole-row copy from moving them either.
                title = CASE
                    WHEN status IN ('completed', 'skipped') THEN title
                    ELSE $3
                END,
                assignee_id = CASE
                    WHEN status IN ('completed', 'skipped') THEN assignee_id
                    ELSE $4
                END,
                -- Terminal statuses are immutable at the row (the
                -- state-machine invariant): a write whose merge was
                -- computed against a pre-completion fetch (dispatcher
                -- assign retries, JetStream redeliveries, any racing
                -- read-modify-write) cannot demote a Completed/Skipped
                -- step back to live.
                status = CASE
                    WHEN status IN ('completed', 'skipped') THEN status
                    ELSE $5
                END,
                completed_on = CASE
                    WHEN status IN ('completed', 'skipped') THEN completed_on
                    ELSE $8
                END,
                sort_order = $6, blocked_by = $7,
                metadata = CASE
                    WHEN status IN ('completed', 'skipped') THEN metadata
                    ELSE $9
                END,
                notes = CASE
                    WHEN status IN ('completed', 'skipped') THEN notes
                    ELSE $10
                END,
                embedded_job = CASE
                    WHEN status IN ('completed', 'skipped') THEN embedded_job
                    ELSE $11
                END,
                updated_at = $12,
                -- The ready stamp is written ONCE, at the write that
                -- lands the step in `ready` (a pending → ready
                -- promotion arrives here), and no later write moves it
                -- — the property `updated_at` cannot have, and the one
                -- the queue-age lens (2a0b034e) exists to read. The
                -- inner CASE reads the OLD `status`: a terminal row
                -- keeps its status above, so it must not gain a stamp
                -- here either.
                became_ready_at = COALESCE(became_ready_at, CASE
                    WHEN status NOT IN ('completed', 'skipped')
                         AND $5 = 'ready' THEN $12
                END),
                -- The authored completion contract (`fields`) takes
                -- the same freeze as metadata: live rows accept the
                -- write, terminal rows keep theirs. This column was
                -- absent from the list entirely, so a 204'd update
                -- silently dropped it and every step's contract was
                -- write-once at materialization (a07cfddd).
                fields = CASE
                    WHEN status IN ('completed', 'skipped') THEN fields
                    ELSE $13
                END,
                -- Who and when (c17871fe): the handler stamps both at
                -- the flip to `completed`, and the row freezes them
                -- with the status — the same CASE `completed_on` takes,
                -- so a stale re-PUT can no more re-attribute a finished
                -- step than it can demote one.
                completed_by = CASE
                    WHEN status IN ('completed', 'skipped') THEN completed_by
                    ELSE $14
                END,
                completed_at = CASE
                    WHEN status IN ('completed', 'skipped') THEN completed_at
                    ELSE $15
                END
            WHERE id = $1
            "#,
        )
        .bind(*step.id.inner().as_uuid())
        .bind(&step.kind)
        .bind(&step.title)
        .bind(&step.assignee_id)
        .bind(step_status_str(step.status))
        .bind(step.sort_order)
        .bind(blocked_by_uuids(&step.blocked_by))
        .bind(step.completed_on)
        .bind(&step.metadata)
        .bind(&step.notes)
        .bind(step.embedded_job.map(|j| *j.inner().as_uuid()))
        .bind(now)
        .bind(serde_json::to_value(&step.fields).unwrap_or_default())
        .bind(step.completed_by.as_ref().map(ToString::to_string))
        .bind(step.completed_at)
        .execute(&mut *tx)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;

        if result.rows_affected() == 0 {
            return Err(JobsError::StepNotFound(step.id));
        }
        // THE VOIDS (design 87329a13). The UPDATE above never names
        // `sign_offs` — stamps are appended by `append_sign_off` alone,
        // so a read-modify-write cannot clobber one — but a PUT that
        // moved the step's shape killed its live stamps on its copy,
        // and the row must record that in this same transaction, beside
        // the STEP_UPDATED and the invalidation event that say so. Only
        // a void crosses (`apply_voids`): nothing is added, dropped or
        // revived, whatever copy of the stamps the caller holds. A
        // terminal row keeps what it completed with.
        if !matches!(current.status, StepStatus::Completed | StepStatus::Skipped) {
            let mut kept = current.clone();
            kept.apply_voids(&step.sign_offs);
            if kept.sign_offs != current.sign_offs {
                write_sign_offs(&mut tx, &kept).await?;
            }
        }
        // OUTBOX (phase 2): the caller's events (STEP_UPDATED +
        // completion/ready/done markers) record with the row.
        let stored=sqlx::query_as::<_,VersionedStepRow>(&format!("{VERSIONED_STEP_SELECT} WHERE id=$1"))
            .bind(*step.id.inner().as_uuid()).fetch_one(&mut *tx).await.map_err(|error|JobsError::Storage(error.to_string()))?;
        let stored=row_to_step(stored.step)?;
        let facts=if current.status==StepStatus::Active && current.metadata.get(crate::flow_resources::TOKEN_KEY).is_some() && stored.status!=StepStatus::Active {
            crate::flow_resources::stored_exit_events(events,step,&stored)?
        }else{events.to_vec()};
        for event in &facts {
            boss_events::outbox::record_event_in_tx(&mut tx, event).await.map_err(JobsError::Storage)?;
        }
        crate::flow_resources_pg::release(&mut tx,&current,&stored,&facts,false).await?;
        Ok(())
        }.await;
        crate::flow_resources_pg::finish_write(tx, outcome, "step write").await
    }

    /// Constructor variant that retains the connection URLs for the
    /// demo-loop reset: `db_url` for the `boss-rebuild-all` subprocess,
    /// `nats_url` for the delivery-buffer purge. `db_url` falls back to
    /// `BOSS_POSTGRES_URL` or a hardcoded default when absent;
    /// `nats_url` falls back to `BOSS_NATS_URL`, and the purge is
    /// skipped if neither is set.
    pub fn with_urls(pool: PgPool, db_url: String, nats_url: String) -> Self {
        Self {
            db_url: Some(db_url),
            nats_url: Some(nats_url),
            ..Self::for_native_selection(crate::native_selection_store::NativeSelectionStore::new(
                pool,
            ))
        }
    }
}

// ---------------------------------------------------------------------------
// Row types
// ---------------------------------------------------------------------------

#[derive(sqlx::FromRow)]
struct EstateNodeRow {
    id: String,
    label: String,
    address: String,
    role: String,
    roles: Vec<String>,
    cpu: Option<i32>,
    memory_gb: Option<i32>,
    disk_gb: Option<i32>,
    notes: Option<String>,
    retired: bool,
    disks: serde_json::Value,
}

#[derive(sqlx::FromRow)]
struct JobRow {
    id: uuid::Uuid,
    kind: String,
    workflow_version: i32,
    subject_kind: String,
    subject_id: String,
    title: String,
    owner_id: String,
    status: String,
    /// `priority_number AS priority`: the number (car 2b-2b-2c). The
    /// TEXT `priority` word beside it is what an older image reads.
    priority: i16,
    opened_on: chrono::NaiveDate,
    opened_at: Option<chrono::DateTime<chrono::Utc>>,
    due_on: Option<chrono::NaiveDate>,
    closed_on: Option<chrono::NaiveDate>,
    metadata: serde_json::Value,
    tags: Vec<String>,
    partition: String,
}

const JOB_BY_ID_QUERY: &str = "SELECT id, kind, workflow_version, subject_kind, subject_id, title, owner_id, status, priority_number AS priority, opened_on, opened_at, due_on, closed_on, metadata, tags, partition FROM jobs WHERE id = $1";

/// A frame's completed terminal's metadata, written with its STEP_UPDATED
/// in the caller's transaction — the shape the hand-off's
/// `admission_refused` record uses. Only a still-completed row is written.
async fn write_terminal_metadata_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    step: &Step,
    stamp: &boss_core::publisher::EventStamp,
) -> Result<(), JobsError> {
    use crate::events::{STEP_UPDATED, step_state_payload};
    let written = sqlx::query(
        "UPDATE steps SET metadata = $2, updated_at = $3 WHERE id = $1 AND status = 'completed'",
    )
    .bind(*step.id.inner().as_uuid())
    .bind(&step.metadata)
    .bind(stamp.timestamp)
    .execute(&mut **tx)
    .await
    .map_err(|error| JobsError::Storage(error.to_string()))?;
    if written.rows_affected() == 0 {
        return Ok(());
    }
    let event = stamp.event(STEP_UPDATED, step_state_payload(step));
    crate::packet_budget::admit(&event, true).map_err(JobsError::OverBudget)?;
    boss_events::outbox::record_event_in_tx(tx, &event)
        .await
        .map_err(JobsError::Storage)
}

/// The outputs `station`'s last visit left on the packet and this return
/// takes off it (`station_returns::outputs_of_the_last_visit`), each frame
/// judged by the version it was pinned to.
async fn last_visit_outputs_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    job: &Job,
    (events, frames): (
        &[boss_core::event::Event],
        &[crate::station_frames::StationFrame],
    ),
    station: &str,
    steps: &[Step],
) -> Result<Vec<String>, JobsError> {
    let mut since = Vec::new();
    for frame in crate::station_returns::returned_since_last_visit(events, frames, station) {
        since.push((frame, frame_protocol_in(tx, frame).await?));
    }
    crate::station_returns::outputs_of_the_last_visit(job, &since, steps)
        .map_err(JobsError::SelectionConflict)
}

/// The protocol a frame was admitted under, at its pinned version.
async fn frame_protocol_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    frame: &crate::station_frames::StationFrame,
) -> Result<crate::registry::WorkflowSpec, JobsError> {
    let admitted = &frame.admitted;
    crate::registry::workflow_version_in(
        &mut **tx,
        &admitted.workflow_kind,
        admitted.workflow_version,
    )
    .await
    .map_err(|error| JobsError::Storage(error.to_string()))?
    .ok_or_else(|| {
        JobsError::Storage(format!(
            "station frame {} is pinned to {}@v{}, which the registry does not hold",
            frame.id, admitted.workflow_kind, admitted.workflow_version
        ))
    })
}

/// The packet-output writer (dbcc0fed): on a frame's return, every
/// completed step of the frame that the pinned protocol's
/// `metadata.packet_outputs` names as a producer copies its declared
/// evidence onto the packet (`station_returns::plan_packet_outputs`), and
/// what the same station's last visit returned comes off in the same write
/// (4d416279), so the packet never holds two outcomes of one station.
/// The caller holds the packet and its steps locked; the merged metadata
/// is judged against the packet protocol's metadata declaration, written,
/// and its JOB_UPDATED state event recorded in the caller's transaction.
/// Returns the packet as it now stands, unchanged when nothing is owed.
async fn packet_outputs_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    job: Job,
    (events, frames): (
        &[boss_core::event::Event],
        &[crate::station_frames::StationFrame],
    ),
    spec: &crate::registry::WorkflowSpec,
    steps: &[Step],
    in_frame: &std::collections::HashSet<StepId>,
    stamp: &boss_core::publisher::EventStamp,
) -> Result<Job, JobsError> {
    let mut patch = serde_json::Map::new();
    let mut judged = job.clone();
    if let Some(frame) = frames.iter().rfind(|frame| frame.returned.is_none()) {
        let station = &frame.admitted.station;
        for field in last_visit_outputs_in(tx, &job, (events, frames), station, steps).await? {
            if let Some(metadata) = judged.metadata.as_object_mut() {
                metadata.remove(&field);
            }
            // A null takes the key off, as it does at the merge door.
            patch.insert(field, serde_json::Value::Null);
        }
    }
    for step in steps
        .iter()
        .filter(|step| in_frame.contains(&step.id) && step.status == StepStatus::Completed)
    {
        let plan = crate::station_returns::plan_packet_outputs(&judged, frames, spec, step)
            .map_err(JobsError::SelectionConflict)?;
        patch.extend(plan.into_iter().flat_map(|plan| plan.values));
    }
    if patch.is_empty() {
        return Ok(job);
    }
    let schema: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT metadata_schema FROM workflows WHERE kind=$1 AND version=$2 AND status <> 'draft'",
    )
    .bind(&job.kind)
    .bind(job.workflow_version)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| JobsError::Storage(error.to_string()))?;
    if let Some(schema) = schema {
        crate::metadata_immutability::validate_protocol_patch(&schema, &job.metadata, &patch)
            .map_err(JobsError::ImmutableMetadata)?;
    }
    let (cleared, written): (Vec<_>, Vec<_>) =
        patch.into_iter().partition(|(_, value)| value.is_null());
    let cleared: Vec<String> = cleared.into_iter().map(|(field, _)| field).collect();
    let row = sqlx::query_as::<_, JobRow>(
        r#"
        UPDATE jobs SET
            metadata = (metadata - $4::text[]) || $2::jsonb,
            updated_at = $3
        WHERE id = $1 AND jsonb_typeof(metadata) = 'object'
        RETURNING id, kind, workflow_version, subject_kind, subject_id, title, owner_id,
                  status, priority_number AS priority, opened_on, opened_at, due_on, closed_on, metadata, tags, partition
        "#,
    )
    .bind(*job.id.inner().as_uuid())
    .bind(serde_json::Value::Object(written.into_iter().collect()))
    .bind(stamp.timestamp)
    .bind(&cleared)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| JobsError::Storage(e.to_string()))?;
    let Some(row) = row else {
        return Err(JobsError::NotFound(job.id));
    };
    let job = row_to_job(row);
    let event = stamp.event(
        crate::events::JOB_UPDATED,
        serde_json::to_value(&job).unwrap_or_default(),
    );
    crate::packet_budget::admit(&event, true).map_err(JobsError::OverBudget)?;
    boss_events::outbox::record_event_in_tx(tx, &event)
        .await
        .map_err(JobsError::Storage)?;
    Ok(job)
}

/// One priority move on a row the caller already holds locked: its
/// record appended ([`crate::priority::move_patch`]), judged against the
/// pinned protocol's metadata declaration, the column and list written,
/// and the JOB_UPDATED state event built from the post-write row
/// recorded in the same transaction (OUTBOX). The priority door writes
/// the moved packet and, when it rises with it, the bundle parent the
/// packet waits on through this one path (backlog 227e8b8a).
async fn priority_move_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    current: &Job,
    to: Priority,
    why: &str,
    over: Option<&crate::priority::OverBound>,
    stamp: &boss_core::publisher::EventStamp,
) -> Result<Job, JobsError> {
    let patch = crate::priority::move_patch(
        current,
        to,
        &stamp.actor().to_string(),
        why,
        stamp.timestamp,
        over,
    )
    .map_err(JobsError::ImmutableMetadata)?;
    let schema: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT metadata_schema FROM workflows WHERE kind=$1 AND version=$2 AND status <> 'draft'",
    )
    .bind(&current.kind)
    .bind(current.workflow_version)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| JobsError::Storage(error.to_string()))?;
    if let Some(schema) = schema {
        crate::metadata_immutability::validate_protocol_patch(&schema, &current.metadata, &patch)
            .map_err(JobsError::ImmutableMetadata)?;
    }
    let row = sqlx::query_as::<_, JobRow>(
        r#"
        UPDATE jobs SET
            priority = $2,
            priority_number = $5,
            metadata = (CASE WHEN jsonb_typeof(metadata) = 'object'
                             THEN metadata ELSE '{}'::jsonb END
                        || $3::jsonb),
            updated_at = $4
        WHERE id = $1
        RETURNING id, kind, workflow_version, subject_kind, subject_id, title, owner_id,
                  status, priority_number AS priority, opened_on, opened_at, due_on, closed_on, metadata, tags, partition
        "#,
    )
    .bind(*current.id.inner().as_uuid())
    .bind(priority_str(to))
    .bind(serde_json::Value::Object(patch))
    .bind(stamp.timestamp)
    .bind(priority_number(to))
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| JobsError::Storage(e.to_string()))?;
    let Some(row) = row else {
        return Err(JobsError::NotFound(current.id));
    };
    let job = row_to_job(row);
    // OUTBOX: the state event is the post-write row, recorded with it.
    let event = stamp.event(
        crate::events::JOB_UPDATED,
        serde_json::to_value(&job).unwrap_or_default(),
    );
    boss_events::outbox::record_event_in_tx(tx, &event)
        .await
        .map_err(JobsError::Storage)?;
    Ok(job)
}

async fn signer_job_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    guard: &crate::signer_write::SignerWriteGuard,
    stamp: &boss_core::publisher::EventStamp,
) -> Result<(), JobsError> {
    // Job writers precede step writers: hold the actual scope inputs until
    // COMMIT, not just a handler's earlier read of owner/department/subject.
    let row = sqlx::query_as::<_, JobRow>(&format!("{JOB_BY_ID_QUERY} FOR SHARE"))
        .bind(*guard.job().id.inner().as_uuid())
        .fetch_optional(&mut **tx)
        .await
        .map_err(|error| JobsError::Storage(error.to_string()))?;
    let job = row.map(row_to_job);
    guard.check_job(job.as_ref(), stamp)
}

#[derive(sqlx::FromRow, serde::Deserialize)]
pub(crate) struct StepRow {
    id: uuid::Uuid,
    job_id: uuid::Uuid,
    kind: String,
    title: String,
    spec_slug: Option<String>,
    assignee_id: Option<String>,
    status: String,
    sort_order: i32,
    blocked_by: Vec<uuid::Uuid>,
    sign_offs_required: serde_json::Value,
    assurance_required: Option<String>,
    sign_offs: serde_json::Value,
    fields: serde_json::Value,
    completed_on: Option<chrono::NaiveDate>,
    metadata: serde_json::Value,
    notes: Option<String>,
    step_plugin_version: i32,
    embedded_job: Option<uuid::Uuid>,
    completed_by: Option<String>,
    completed_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// A step row with the version it was read at — `xmin`, the id of the
/// transaction that last wrote the row, which EVERY write moves and no
/// read does ([`StepVersion`], backlog 6ec22d71). Selected with the row
/// in one statement, so the version is the version of exactly the
/// values read.
#[derive(sqlx::FromRow)]
struct VersionedStepRow {
    #[sqlx(flatten)]
    step: StepRow,
    row_version: i64,
}

/// `xid` has no integer cast; its text form is the unsigned 32-bit id,
/// which a bigint holds whole.
const VERSIONED_STEP_SELECT: &str = "SELECT id, job_id, kind, title, spec_slug, assignee_id, \
     status, sort_order, blocked_by, sign_offs_required, assurance_required, sign_offs, fields, \
     completed_on, metadata, notes, step_plugin_version, embedded_job, completed_by, \
     completed_at, xmin::text::bigint AS row_version FROM steps";

/// Reserve the mode every eventual step UPDATE needs before its row lock.
/// ROW SHARE alone lets native selection fence the population, then wait on
/// our row while our UPDATE waits on that fence (review ef1836b7, B1).
async fn reserve_step_write(conn: &mut sqlx::PgConnection) -> Result<(), JobsError> {
    sqlx::query("LOCK TABLE steps IN ROW EXCLUSIVE MODE")
        .execute(conn)
        .await
        .map_err(|error| JobsError::Storage(error.to_string()))?;
    Ok(())
}

/// A step's `step_shape_hash` as the row stands, read under the row's
/// lock — the "before" a content write compares its result to, so the
/// stamps it leaves behind are judged against what they were attesting
/// at the write, not at some earlier read (design 87329a13). `None`
/// when there is no such row; the caller's own statement says why.
async fn shape_under_lock(
    conn: &mut sqlx::PgConnection,
    id: &StepId,
) -> Result<Option<String>, JobsError> {
    reserve_step_write(conn).await?;
    let row: Option<(String, serde_json::Value)> =
        sqlx::query_as("SELECT title, metadata FROM steps WHERE id = $1 FOR UPDATE")
            .bind(*id.inner().as_uuid())
            .fetch_optional(conn)
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
    Ok(row.map(|(title, metadata)| boss_core::job::step_shape_hash(&title, &metadata)))
}

/// Write back a step's stamps after a void — the one statement besides
/// `append_sign_off` that names `sign_offs`, and every caller hands it
/// the row's own stamps with voids landed on them and nothing else
/// changed (design 87329a13).
async fn write_sign_offs(conn: &mut sqlx::PgConnection, step: &Step) -> Result<(), JobsError> {
    sqlx::query("UPDATE steps SET sign_offs = $2 WHERE id = $1")
        .bind(*step.id.inner().as_uuid())
        .bind(serde_json::to_value(&step.sign_offs).map_err(|e| JobsError::Storage(e.to_string()))?)
        .execute(conn)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
    Ok(())
}

/// Joined row backing [`PgJobs::list_assignments`] — a `StepRow`
/// (flattened) plus the minimum Job context the pull surface needs.
/// `j.kind` is aliased to `workflow` so it doesn't collide with the
/// flattened `StepRow.kind` (the step kind).
#[derive(sqlx::FromRow)]
struct AssignmentRowSql {
    #[sqlx(flatten)]
    step: StepRow,
    job_title: String,
    due_on: Option<chrono::NaiveDate>,
    opened_on: chrono::NaiveDate,
    workflow: String,
    workflow_version: i32,
    subject_kind: String,
    subject_id: String,
    /// `j.priority_number AS priority`, as on [`JobRow`].
    priority: i16,
    partition: String,
    tags: Vec<String>,
    /// `j.metadata -> 'red_trains'` — the strike stamp (d6e53a35),
    /// read as JSON so a malformed stamp goes
    /// through the same reader the yard uses rather than failing the
    /// row on a cast.
    red_trains: Option<serde_json::Value>,
    company_outcome: Option<serde_json::Value>,
    recovery_metadata: serde_json::Value,
    block_metadata: serde_json::Value,
}

impl AssignmentRowSql {
    fn deferred(&self) -> Option<String> {
        let hurried = crate::block::hurried(parse_priority(self.priority));
        crate::block::deferred(&self.workflow, hurried, &self.block_metadata)
    }
}

// ---------------------------------------------------------------------------
// Conversion
// ---------------------------------------------------------------------------

pub(crate) async fn get_job_on<'a>(
    executor: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
    id: &JobId,
) -> Result<Option<Job>, JobsError> {
    // One spelling of the by-id read (merge of #964 into this car,
    // 2026-10-06): the signer's `FOR SHARE` scope read (`signer_job_in`)
    // and every reader through this function take the same columns.
    let row = sqlx::query_as::<_, JobRow>(JOB_BY_ID_QUERY)
        .bind(*id.inner().as_uuid())
        .fetch_optional(executor)
        .await
        .map_err(|error| JobsError::Storage(error.to_string()))?;
    Ok(row.map(row_to_job))
}

async fn station_claim_receipt_on<'a>(
    executor: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
    request_id: uuid::Uuid,
) -> Result<Option<crate::station_claim::SelectionReceipt>, JobsError> {
    let stored: Option<String> =
        sqlx::query_scalar("SELECT receipt FROM station_claim_receipts WHERE request_id = $1")
            .bind(request_id)
            .fetch_optional(executor)
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
    stored
        .map(crate::station_claim::SelectionReceipt::from_json)
        .transpose()
}

pub(crate) async fn open_population_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<Vec<Job>, JobsError> {
    let rows = sqlx::query_as::<_, JobRow>("SELECT id, kind, workflow_version, subject_kind, subject_id, title, owner_id, status, priority_number AS priority, opened_on, opened_at, due_on, closed_on, metadata, tags, partition FROM jobs WHERE status = 'open' ORDER BY id")
        .fetch_all(&mut **tx)
        .await
        .map_err(|error| JobsError::Storage(error.to_string()))?;
    Ok(rows.into_iter().map(row_to_job).collect())
}

/// An open packet's row with the version it was read at, the job's half of
/// [`VersionedStepRow`].
#[derive(sqlx::FromRow)]
struct VersionedJobRow {
    #[sqlx(flatten)]
    job: JobRow,
    row_version: i64,
}

/// [`VERSIONED_STEP_SELECT`] for a pull's first read: a step that is not
/// READY cannot be handed out, so its metadata and fields stay behind, but
/// for the `disposition` a completed one routed its packet by
/// ([`crate::selection_population`] says who reads it and what this saves).
const SELECTABLE_STEP_SELECT: &str = "SELECT id, job_id, kind, title, spec_slug, assignee_id, \
     status, sort_order, blocked_by, sign_offs_required, assurance_required, sign_offs, \
     CASE WHEN status = 'ready' THEN fields ELSE '[]'::jsonb END AS fields, completed_on, \
     CASE status WHEN 'ready' THEN metadata \
     WHEN 'completed' THEN jsonb_build_object('disposition', metadata -> 'disposition') \
     ELSE '{}'::jsonb END AS metadata, notes, step_plugin_version, embedded_job, completed_by, \
     completed_at, xmin::text::bigint AS row_version FROM steps";

/// Every open packet and its steps, each row with its version, for a
/// pull's preparation (backlog 312c9917). One statement for the packets
/// where the paged list took a page and a count for each thousand, in the
/// list's own order, and one for the steps of those `scope` admits, whole
/// only where a pull could hand the step out ([`SELECTABLE_STEP_SELECT`]).
async fn prepared_population_on(
    conn: &mut sqlx::PgConnection,
    scope: &JobScope,
) -> Result<crate::selection_population::PreparedPopulation, JobsError> {
    let storage = |error: sqlx::Error| JobsError::Storage(error.to_string());
    let jobs = sqlx::query_as::<_, VersionedJobRow>("SELECT id, kind, workflow_version, subject_kind, subject_id, title, owner_id, status, priority_number AS priority, opened_on, opened_at, due_on, closed_on, metadata, tags, partition, xmin::text::bigint AS row_version FROM jobs WHERE status = 'open' ORDER BY opened_on DESC, created_at DESC, id")
        .fetch_all(&mut *conn)
        .await
        .map_err(storage)?
        .into_iter()
        .map(|row| (row_to_job(row.job), row.row_version))
        .collect();
    let mut population = crate::selection_population::PreparedPopulation::admit(scope, jobs);
    let ids = population.admitted();
    if !ids.is_empty() {
        let steps = sqlx::query_as::<_, VersionedStepRow>(&format!(
            "{SELECTABLE_STEP_SELECT} WHERE job_id = ANY($1) ORDER BY job_id, sort_order, id"
        ))
        .bind(&ids)
        .fetch_all(&mut *conn)
        .await
        .map_err(storage)?
        .into_iter()
        .map(|row| Ok((row_to_step(row.step)?, row.row_version)))
        .collect::<Result<_, JobsError>>()?;
        population.attach_steps(steps);
    }
    Ok(population)
}

/// Every open packet's id and row version, by id.
pub(crate) async fn open_job_versions_on<'a>(
    executor: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
) -> Result<Vec<(uuid::Uuid, i64)>, JobsError> {
    sqlx::query_as("SELECT id, xmin::text::bigint FROM jobs WHERE status = 'open' ORDER BY id")
        .fetch_all(executor)
        .await
        .map_err(|error| JobsError::Storage(error.to_string()))
}

/// Every open packet's id and row version, in the packet list's order.
pub(crate) async fn listed_job_versions_on<'a>(
    executor: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
) -> Result<Vec<(uuid::Uuid, i64)>, JobsError> {
    sqlx::query_as(
        "SELECT id, xmin::text::bigint FROM jobs WHERE status = 'open' \
         ORDER BY opened_on DESC, created_at DESC, id",
    )
    .fetch_all(executor)
    .await
    .map_err(|error| JobsError::Storage(error.to_string()))
}

/// Every step of the packets named: its id, its packet and its row version,
/// in [`steps_for_jobs_on`]'s order.
pub(crate) async fn step_versions_on<'a>(
    executor: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
    job_ids: &[uuid::Uuid],
) -> Result<Vec<(uuid::Uuid, uuid::Uuid, i64)>, JobsError> {
    sqlx::query_as(
        "SELECT id, job_id, xmin::text::bigint FROM steps WHERE job_id = ANY($1) \
         ORDER BY job_id, sort_order, id",
    )
    .bind(job_ids)
    .fetch_all(executor)
    .await
    .map_err(|error| JobsError::Storage(error.to_string()))
}

/// [`step_versions_on`] with each step's recorded ready flip, which is in no
/// [`Step`].
pub(crate) async fn step_stamps_on<'a>(
    executor: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
    job_ids: &[uuid::Uuid],
) -> Result<Vec<(uuid::Uuid, uuid::Uuid, i64, Option<DateTime<Utc>>)>, JobsError> {
    sqlx::query_as(
        "SELECT id, job_id, xmin::text::bigint, became_ready_at FROM steps \
         WHERE job_id = ANY($1) ORDER BY job_id, sort_order, id",
    )
    .bind(job_ids)
    .fetch_all(executor)
    .await
    .map_err(|error| JobsError::Storage(error.to_string()))
}

/// The id and row version of every packet one of whose steps became ready or
/// completed at or after `since`. Both stamps are indexed (schema
/// 20261110150000), so it costs what the window holds.
pub(crate) async fn touched_job_versions_on<'a>(
    executor: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
    since: DateTime<Utc>,
) -> Result<Vec<(uuid::Uuid, i64)>, JobsError> {
    sqlx::query_as(
        "SELECT j.id, j.xmin::text::bigint FROM jobs j WHERE j.id IN ( \
             SELECT s.job_id FROM steps s \
             WHERE s.became_ready_at >= $1 OR s.completed_at >= $1)",
    )
    .bind(since)
    .fetch_all(executor)
    .await
    .map_err(|error| JobsError::Storage(error.to_string()))
}

/// The packets named, whole.
pub(crate) async fn jobs_by_id_on<'a>(
    executor: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
    ids: &[uuid::Uuid],
) -> Result<Vec<Job>, JobsError> {
    let rows = sqlx::query_as::<_, JobRow>(
        "SELECT id, kind, workflow_version, subject_kind, subject_id, title, owner_id, status, priority_number AS priority, opened_on, opened_at, due_on, closed_on, metadata, tags, partition FROM jobs WHERE id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(executor)
    .await
    .map_err(|error| JobsError::Storage(error.to_string()))?;
    Ok(rows.into_iter().map(row_to_job).collect())
}

/// The steps named, whole.
pub(crate) async fn steps_by_id_on<'a>(
    executor: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
    ids: &[uuid::Uuid],
) -> Result<Vec<Step>, JobsError> {
    let rows = sqlx::query_as::<_, VersionedStepRow>(&format!(
        "{VERSIONED_STEP_SELECT} WHERE id = ANY($1)"
    ))
    .bind(ids)
    .fetch_all(executor)
    .await
    .map_err(|error| JobsError::Storage(error.to_string()))?;
    rows.into_iter().map(|row| row_to_step(row.step)).collect()
}

/// One step-population read for both the repository port and the native
/// transaction. The transaction passes its own connection, so batching
/// cannot move revalidation outside its snapshot or reset its deadline.
pub(crate) async fn steps_for_jobs_on<'a>(
    executor: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
    job_ids: &[JobId],
) -> Result<Vec<Step>, JobsError> {
    if job_ids.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<uuid::Uuid> = job_ids.iter().map(|id| *id.inner().as_uuid()).collect();
    let storage = |error: sqlx::Error| JobsError::Storage(error.to_string());
    let rows = sqlx::query(&format!("{VERSIONED_STEP_SELECT} WHERE job_id = ANY($1)"))
        .bind(&ids)
        .fetch_all(executor)
        .await
        .map_err(storage)?;
    let mut steps = Vec::with_capacity(rows.len());
    for row in rows {
        let step_id: uuid::Uuid = row.try_get("id").map_err(storage)?;
        let job_id: uuid::Uuid = row.try_get("job_id").map_err(storage)?;
        let unreadable = |error| {
            JobsError::Storage(format!(
                "unreadable step {step_id} of packet {job_id}: {error}"
            ))
        };
        let decoded =
            VersionedStepRow::from_row(&row).map_err(|error| unreadable(error.to_string()))?;
        steps.push(row_to_step(decoded.step).map_err(|error| unreadable(error.to_string()))?);
    }
    // Match the former PostgreSQL ordering, including equal sort_order
    // and UUID order, without sorting wide metadata on the database.
    steps.sort_unstable_by_key(|step| {
        (
            *step.job_id.inner().as_uuid(),
            step.sort_order,
            *step.id.inner().as_uuid(),
        )
    });
    Ok(steps)
}

/// At READ COMMITTED, one statement shares its snapshot across both
/// populations. A claim transaction can pass its own connection here.
pub(crate) async fn open_feed_runs_on<'a>(
    executor: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
) -> Result<Vec<crate::station_feed::OpenFeedRun>, JobsError> {
    use crate::station_feed::{FeedBuilding, OpenFeedRun, RUN_PACKET};

    type Row = (
        uuid::Uuid,
        Option<String>,
        Option<String>,
        sqlx::types::Json<Vec<FeedBuilding>>,
        Option<sqlx::types::Json<StepStatus>>,
    );
    // The pass a building claim took, and the run's verdict step, are
    // read in the same statement: the urgent pass is held from the
    // building claim through the verdict (review a60f68f4 F1).
    let rows: Vec<Row> = sqlx::query_as(
        r#"SELECT j.id,
            CASE WHEN jsonb_typeof(j.metadata -> $2::text) = 'string' THEN j.metadata ->> $2::text END,
            CASE WHEN jsonb_typeof(j.metadata -> $3::text) = 'string' THEN j.metadata ->> $3::text END,
            COALESCE((
                SELECT jsonb_agg(jsonb_build_object('id', b.id, 'status', b.status, 'claim', b.claim, 'pass', b.pass))
                FROM (
                    SELECT s.id, s.status,
                        CASE WHEN s.status = 'active' THEN s.metadata -> $5::text END AS claim,
                        CASE WHEN jsonb_typeof(s.metadata) = 'object' THEN s.metadata -> $6::text END AS pass
                    FROM steps s WHERE s.job_id = j.id AND s.spec_slug = $4
                    ORDER BY s.sort_order, s.id LIMIT 2
                ) b
            ), '[]'::jsonb),
            (SELECT to_jsonb(v.status) FROM steps v
             WHERE v.job_id = j.id AND v.spec_slug = $7
             ORDER BY v.sort_order, v.id LIMIT 1)
        FROM jobs j WHERE j.kind = $1 AND j.status = 'open'
        ORDER BY j.id"#,
    )
    .bind(crate::agent_budget::RUN_KIND)
    .bind(crate::resources::RUN_PROFILE_KEY)
    .bind(RUN_PACKET)
    .bind(crate::car_release::BUILDING_SLUG)
    .bind(crate::flow_resources::TOKEN_KEY)
    .bind(crate::station_feed::FEED_PASS_KEY)
    .bind(crate::station_feed::VERDICT_SLUG)
    .fetch_all(executor)
    .await
    .map_err(|error| JobsError::Storage(error.to_string()))?;
    Ok(rows
        .into_iter()
        .map(
            |(id, profile, packet, sqlx::types::Json(building), verdict)| OpenFeedRun {
                id: JobId::from_uuid(id),
                profile,
                packet: packet.filter(|packet| !packet.trim().is_empty()),
                building,
                verdict: verdict.map(|sqlx::types::Json(status)| status),
            },
        )
        .collect())
}

fn row_to_job(r: JobRow) -> Job {
    Job {
        id: JobId::from_uuid(r.id),
        kind: r.kind,
        workflow_version: r.workflow_version,
        subject: parse_subject(&r.subject_kind, &r.subject_id),
        title: r.title,
        owner_id: r.owner_id,
        status: parse_job_status(&r.status),
        priority: parse_priority(r.priority),
        opened_on: r.opened_on,
        opened_at: r.opened_at,
        due_on: r.due_on,
        closed_on: r.closed_on,
        metadata: r.metadata,
        tags: r.tags,
        partition: parse_partition(&r.partition),
    }
}

/// The `jobs.partition` column read back. The CHECK constraint
/// (20260915221611) makes an unknown word unreachable; if one ever
/// arrives it reads as the SIMULATED company, never real — the one
/// direction a partition read is allowed to be wrong in.
pub(crate) fn parse_partition(s: &str) -> Partition {
    s.parse().unwrap_or(Partition::Simulated)
}

pub(crate) fn row_to_step(r: StepRow) -> Result<Step, JobsError> {
    Ok(Step {
        id: StepId::from_uuid(r.id),
        job_id: JobId::from_uuid(r.job_id),
        kind: r.kind,
        title: r.title,
        spec_slug: r.spec_slug,
        assignee_id: r.assignee_id,
        status: parse_step_status(&r.status).ok_or_else(|| step_status_err(&r.status))?,
        sort_order: r.sort_order,
        blocked_by: r.blocked_by.into_iter().map(StepId::from_uuid).collect(),
        sign_offs_required: serde_json::from_value(r.sign_offs_required).unwrap_or_default(),
        // An unrecognised value reads as None — "the kind's floor" —
        // rather than failing the whole row. A step whose requirement
        // cannot be parsed is still a step someone needs to see.
        assurance_required: r
            .assurance_required
            .as_deref()
            .and_then(|v| serde_json::from_value(serde_json::Value::String(v.to_string())).ok()),
        sign_offs: serde_json::from_value(r.sign_offs).unwrap_or_default(),
        fields: serde_json::from_value(r.fields).unwrap_or_default(),
        completed_on: r.completed_on,
        // `ActorId::from_str` is infallible: a stored id parses to the
        // typed actor it was written from (bare → Human,
        // `automation:` → Automation, `<mode>:<model>` → Agent).
        completed_by: r
            .completed_by
            .as_deref()
            .map(str::parse)
            .and_then(Result::ok),
        completed_at: r.completed_at,
        metadata: r.metadata,
        notes: r.notes,
        step_plugin_version: r.step_plugin_version,
        embedded_job: r.embedded_job.map(JobId::from_uuid),
    })
}

/// Outbound serializer — Subject → `(subject_kind, subject_id)`
/// tuple for SQL bind on INSERT/UPDATE.
///
/// Wave 7: calls the trait's `kind()` and `id()` directly. Both
/// return slices borrowed from the Subject (Wave 7 widened
/// `kind()` from `&'static str` to `&str` so CustomSubject can
/// surface its runtime `custom_kind`).
///
/// Pairs with [`parse_subject`] below, which is the explicit
/// row → Subject entry point.
pub(crate) fn subject_parts(s: &impl boss_core::primitives::Subject) -> (&str, &str) {
    (s.kind(), s.id())
}

/// Inbound deserializer — `(subject_kind, subject_id)` columns
/// → Subject.
///
/// Trivial: Subject is a `(kind, id)` tuple, so any non-empty pair
/// round-trips unchanged — there's no kind→variant `match`.
/// Validation against the subject_kinds registry happens at write
/// time (`check_custom_subject` in the HTTP handler); reads trust
/// the row.
fn parse_subject(kind: &str, ref_id: &str) -> Subject {
    Subject::new(kind, ref_id)
}

/// The `jobs.status` column read back. Its CHECK constraint
/// (20260924123307) admits exactly these four words — `blocked` and
/// `pending-sign-off` were retired with their enum variants (backlog
/// 3c3dc8f3) — so the fallback arm is unreachable from a real row.
pub(crate) fn parse_job_status(s: &str) -> JobStatus {
    match s {
        "draft" => JobStatus::Draft,
        "open" => JobStatus::Open,
        "closed" => JobStatus::Closed,
        "cancelled" => JobStatus::Cancelled,
        _ => JobStatus::Draft,
    }
}

pub(crate) fn job_status_str(s: JobStatus) -> &'static str {
    match s {
        JobStatus::Draft => "draft",
        JobStatus::Open => "open",
        JobStatus::Closed => "closed",
        JobStatus::Cancelled => "cancelled",
    }
}

/// The priority read back from `jobs.priority_number` (car 2b-2b-2c of
/// design 67f17da0, D6; every read selects it `AS priority`). Its CHECK
/// holds it to 0..=1000, so every stored value is a priority; one the
/// CHECK let through and the type refuses cannot exist, and reads as
/// standard, as an unknown word did.
///
/// The NUMBER is read, not the word beside it, so that the car which
/// stores a number between the words can be rolled back to this image:
/// this image reads that number as itself (review 9af22dac F1).
fn parse_priority(n: i16) -> Priority {
    u16::try_from(n)
        .ok()
        .and_then(|n| Priority::try_from(n).ok())
        .unwrap_or(Priority::Standard)
}

/// The word the legacy `priority` column stores beside the number
/// ([`crate::priority::stored_word`]: the word at or below it, which its
/// CHECK of the four admits).
pub(crate) fn priority_str(p: Priority) -> &'static str {
    crate::priority::stored_word(p)
}

/// The number every write stores in `jobs.priority_number`, the column
/// every read selects (backlog 9ca42fe5, the writers car). Written by
/// this adapter itself, never left to the migration's trigger, which
/// numbers only one of the four words: a High 500 stored as its word
/// alone would read back as `standard`'s 200. The CHECK holds it to
/// 0..=1000, as `Priority` does, so the fallback is unreachable and
/// would be refused by that CHECK rather than stored.
pub(crate) fn priority_number(p: Priority) -> i16 {
    i16::try_from(p.number()).unwrap_or(-1)
}

/// What a list read's `priority` filter compares `priority_number` with:
/// the number (D1). A number between the consts is a number no row
/// holds yet, so the read answers none, which is the truth, rather than
/// dropping the filter and answering every row. The fallback is
/// unreachable (every priority is 0..=1000) and matches no row.
fn priority_filter(p: Priority) -> i16 {
    i16::try_from(p.number()).unwrap_or(-1)
}

pub(crate) fn review_car_sql(bind: usize) -> String {
    format!(
        "(${bind}::text IS NULL \
        OR metadata @> jsonb_build_object('packet', ${bind}::text, 'step', '{review}') \
        OR metadata @> jsonb_build_object('review', jsonb_build_object('car', ${bind}::text)))",
        review = crate::car::REVIEW_SLUG
    )
}

fn answering_item_sql(bind: usize) -> String {
    format!(
        "(${bind}::text IS NULL OR (kind = 'ship-a-change' AND (\
         metadata @> jsonb_build_object('{primary}', ${bind}::text) OR \
         metadata @> jsonb_build_object('{secondary}', jsonb_build_array(${bind}::text)))))",
        primary = crate::car::BACKLOG_ITEM,
        secondary = crate::car::ALSO_ANSWERS,
    )
}

/// `yard::unawaited_on_its_row`, negated, in SQL. The branches are read
/// as a sub-select, which Postgres hashes under a generic plan too; an
/// `= ANY` on the bind would compare every run with every car's branch.
/// Whatever is absent or of another type leaves the condition NULL, and
/// a NULL keeps the row.
///
/// Returns the list's FROM beside its condition. A held run is about
/// 20 KB of text stored compressed and out of line, and Postgres unpacks
/// it again for every expression that names the column: four or five
/// times a row here, for 5909 rows. So the condition reads a copy
/// unpacked once, as [`kept_metadata_sql`] does (backlog aad6c5db). A
/// list that does not ask joins no copy.
fn unawaited_gate_runs_sql(asked: bool, bind: usize) -> (&'static str, String) {
    if !asked {
        return ("jobs", format!("${bind}::text[] IS NULL"));
    }
    let spent = format!(
        "status = 'closed' AND jsonb_typeof(unpacked->'branch') = 'string' \
         AND unpacked->>'branch' IN (SELECT unnest(${bind}::text[]))"
    );
    (
        "jobs, LATERAL (SELECT metadata || '{}'::jsonb AS unpacked OFFSET 0) AS whole",
        format!(
            "NOT COALESCE(CASE \
             WHEN unpacked ? '{submission}' THEN {spent} \
             AND unpacked #> '{{{submission},source,branch}}' = unpacked->'branch' \
             ELSE unpacked->'train_gate' = 'true'::jsonb OR ({spent}) END, FALSE)",
            submission = crate::gate_reservation::SUBMISSION,
        ),
    )
}

/// The default of [`crate::port::JobsRepository::list_jobs_keeping`] in
/// SQL. A key the row lacks reads as SQL NULL and is left out; a JSON
/// null is a value and is kept.
///
/// Unpacking a long row is what this costs, and each `metadata->key`
/// unpacks it again. So the row is unpacked once, by a `||` that adds
/// nothing, and `OFFSET 0` keeps the planner from undoing that: 200 ms
/// for 4353 cars of 31 KB, where a `->` on the column took 570.
fn kept_metadata_sql(bind: usize) -> String {
    format!(
        "(SELECT COALESCE(jsonb_object_agg(key, value), '{{}}'::jsonb) \
         FROM (SELECT key, unpacked->key AS value \
         FROM (SELECT metadata || '{{}}'::jsonb AS unpacked OFFSET 0) AS whole, \
         unnest(${bind}::text[]) AS key) AS kept \
         WHERE value IS NOT NULL)"
    )
}

async fn car_transfer_history(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    car: JobId,
    candidate: JobId,
) -> Result<Vec<crate::car_release::transfer_write::HistoryRow>, JobsError> {
    use crate::car_release::{
        ORIGINAL_VERDICT_KEY, REVIEW_HISTORY_LIMIT, transfer_write::HistoryRow,
    };

    #[derive(sqlx::FromRow)]
    struct Row {
        #[sqlx(flatten)]
        job: JobRow,
        steps: sqlx::types::Json<Vec<StepRow>>,
        original: Option<String>,
    }
    // At READ COMMITTED one statement gives the population, Building step
    // and first verdict the same snapshot, inside the paired write
    // transaction after the car and its candidate review are locked.
    let rows = sqlx::query_as::<_, Row>(&format!(
        "WITH history AS (
            SELECT id, kind, workflow_version, subject_kind, subject_id, title, owner_id,
                   status, priority_number AS priority, opened_on, opened_at, due_on,
                   closed_on, metadata, tags, partition
            FROM jobs WHERE kind = 'agent-run' AND {} ORDER BY id LIMIT $2
        )
        SELECT history.*,
               COALESCE((SELECT jsonb_agg(to_jsonb(s) ORDER BY s.sort_order, s.id)
                         FROM steps s WHERE s.job_id = history.id), '[]'::jsonb) AS steps,
               CASE WHEN history.id <> $4 THEN (
                   SELECT r.receipt FROM steps s
                   LEFT JOIN step_first_records r ON r.step_id = s.id AND r.key = $3
                   WHERE s.job_id = history.id AND s.spec_slug = 'building'
                   ORDER BY s.sort_order, s.id LIMIT 1
               ) END AS original
        FROM history",
        review_car_sql(1)
    ))
    .bind(car.to_string())
    .bind(REVIEW_HISTORY_LIMIT + 1)
    .bind(ORIGINAL_VERDICT_KEY)
    .bind(*candidate.inner().as_uuid())
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| JobsError::Storage(error.to_string()))?;
    rows.into_iter()
        .map(|row| {
            let steps = row
                .steps
                .0
                .into_iter()
                .map(row_to_step)
                .collect::<Result<_, _>>()?;
            let original = row
                .original
                .map(|raw| serde_json::from_str(&raw))
                .transpose()
                .map_err(|_| JobsError::Storage("invalid first record projection".into()))?;
            Ok(HistoryRow {
                job: row_to_job(row.job),
                steps,
                original,
            })
        })
        .collect()
}

/// `JobFilter::priority_range` as the two SMALLINT bounds a list read
/// compares `priority_number` with (backlog 9ca42fe5). A bound past
/// SMALLINT's top clamps to it, which keeps the same rows: the column's
/// CHECK holds every stored number to 0..=1000. A floor above its
/// ceiling keeps nothing here as in memory, because BETWEEN is not
/// SYMMETRIC unless asked.
fn priority_range_bounds(&(floor, ceiling): &(u16, u16)) -> (i16, i16) {
    let bound = |n: u16| i16::try_from(n).unwrap_or(i16::MAX);
    (bound(floor), bound(ceiling))
}

/// `JobFilter::kind_prefix` as the LIKE pattern that matches it as TEXT:
/// LIKE's own metacharacters (`%`, `_`, and `\`, its default escape)
/// are escaped, then one `%` is appended.
///
/// The prefix used to be formatted straight into the pattern, so `_`
/// matched any character and `?kind_prefix=%` answered every packet,
/// while the in-memory adapter's `starts_with` — and the port's "prefix
/// match on kind" — read it literally. Found by the adapter-parity
/// suite's first run (backlog 67c15125,
/// `tests/the_adapters_agree_on_every_list_filter_pg.rs`).
fn kind_prefix_pattern(prefix: &str) -> String {
    prefix
        .chars()
        .flat_map(|c| match c {
            '%' | '_' | '\\' => vec!['\\', c],
            _ => vec![c],
        })
        .chain(std::iter::once('%'))
        .collect()
}

/// `JobScope::admits` in SQL, spelled once (backlog de6ad265).
///
/// A scope reaches SQL as three binds at consecutive parameters from
/// `first` — the owner, the owner set, the account set — each NULL where
/// the scope's shape does not use it, so all three NULL is
/// `JobScope::All`. `alias` qualifies the jobs table's columns (`""` or
/// `"j."`). `AccountIn` reaches packets ABOUT an account or an employee:
/// a packet about an asset whose id happens to equal an account id stays
/// out, as it does in memory.
///
/// Until 2026-12-02 this clause was typed into nine statements (list,
/// count, census, daily flow, queue age, station window, counts by kind,
/// and the kind ledger twice), each a copy whose `subject_kind` guard
/// could be dropped without any test noticing
/// (`the_kind_ledger_is_the_lists_fold_under_every_scope_pg` now plants
/// the row that notices).
fn job_scope_sql(alias: &str, first: u8) -> String {
    let (owner, owners, accounts) = (first, first + 1, first + 2);
    format!(
        "(${owner}::text IS NULL OR {alias}owner_id = ${owner}) \
         AND (${owners}::text[] IS NULL OR {alias}owner_id = ANY(${owners})) \
         AND (${accounts}::text[] IS NULL \
              OR ({alias}subject_kind IN ('account', 'employee') \
                  AND {alias}subject_id = ANY(${accounts})))"
    )
}

/// [`job_scope_sql`] with only the condition `scope` uses, over the same
/// three binds (an unused one is sent NULL and read by nothing).
///
/// For a statement whose plan must not depend on its values. Postgres
/// may keep ONE plan for a prepared statement, made without them, and
/// there each unused `$n IS NULL OR …` is a guess that most rows are
/// refused: three of them made `queue_age` expect one packet and join by
/// a loop, 8 to 24 s where the other plan took 0.4 (backlog aad6c5db).
fn job_scope_only_sql(alias: &str, scope: &JobScope, first: u8) -> String {
    match scope {
        JobScope::All => "TRUE".into(),
        JobScope::None => "FALSE".into(),
        JobScope::OwnerIs(_) => format!("{alias}owner_id = ${first}"),
        JobScope::OwnerIn(_) => format!("{alias}owner_id = ANY(${})", first + 1),
        JobScope::AccountIn(_) => format!(
            "{alias}subject_kind IN ('account', 'employee') \
             AND {alias}subject_id = ANY(${})",
            first + 2
        ),
    }
}

/// Strict inverse of [`step_status_str`] — for DB round-trips, where
/// the value was written by it and the schema CHECK pins the column
/// to exactly these five. `None` means storage corruption (or a
/// schema/enum drift), which callers surface as a Storage error —
/// the old silent `_ => Pending` catch-all (BC2) quietly reanimated
/// any garbage row as a pending step.
fn parse_step_status(s: &str) -> Option<StepStatus> {
    match s {
        "pending" => Some(StepStatus::Pending),
        "ready" => Some(StepStatus::Ready),
        "active" => Some(StepStatus::Active),
        "completed" => Some(StepStatus::Completed),
        "skipped" => Some(StepStatus::Skipped),
        _ => None,
    }
}

fn step_status_err(s: &str) -> JobsError {
    JobsError::Storage(format!(
        "steps.status holds {s:?} — outside the schema CHECK vocabulary; \
         storage corruption or a schema/enum drift"
    ))
}

pub(crate) fn step_status_str(s: StepStatus) -> &'static str {
    match s {
        StepStatus::Pending => "pending",
        StepStatus::Ready => "ready",
        StepStatus::Active => "active",
        StepStatus::Completed => "completed",
        StepStatus::Skipped => "skipped",
    }
}

pub(crate) fn blocked_by_uuids(ids: &[StepId]) -> Vec<uuid::Uuid> {
    ids.iter().map(|id| *id.inner().as_uuid()).collect()
}

/// Look up the version of the currently-active step plugin for `kind`.
/// Zero when no plugin serves this kind (the step renders through an
/// in-tree surface like repair/inspection/billing), which is the same
/// value the column defaults to on INSERT without this call.
async fn active_plugin_version<'e>(
    exec: impl sqlx::PgExecutor<'e>,
    kind: &str,
) -> Result<i32, JobsError> {
    let row: Option<(i32,)> =
        sqlx::query_as("SELECT version FROM step_plugins WHERE kind = $1 AND status = 'active'")
            .bind(kind)
            .fetch_optional(exec)
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
    Ok(row.map(|(v,)| v).unwrap_or(0))
}

/// The ONE step INSERT (CLAUDE.md §9a): `add_step_at` and
/// `create_job_with_steps_at` both write a step row through this, so
/// the column list, the born-ready CASE and the replay guard cannot
/// drift between the single-step and the whole-packet path. Runs
/// inside the caller's transaction and returns the stored plugin pin,
/// or None on replay, so a caller can record the same version as the row.
async fn insert_step_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    step: &Step,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<i32>, JobsError> {
    if let Err(refused) = crate::qualified_slice::admit_creation(&step.metadata) {
        // An existing id is the original no-op replay, not a new writer.
        // Keep it standing until the caller commits that answer.
        let existing: Option<uuid::Uuid> =
            sqlx::query_scalar("SELECT id FROM steps WHERE id=$1 FOR KEY SHARE")
                .bind(*step.id.inner().as_uuid())
                .fetch_optional(&mut **tx)
                .await
                .map_err(|e| JobsError::Storage(e.to_string()))?;
        return if existing.is_some() {
            Ok(None)
        } else {
            Err(refused)
        };
    }
    // Snapshot the current active plugin version for this step kind
    // so republishing the plugin later doesn't retroactively change
    // which bundle the step is pinned against. Caller-supplied
    // non-zero values win (bulk replay seeding its own versions);
    // zero triggers the lookup. Every writer that records a
    // STEP_CREATED stamps BEFORE building it, through
    // `active_step_plugin_version` (the same query), so the event
    // carries the row's value (backlog aba364fe); this lookup is what a
    // step written with no event gets.
    //
    // RESIDUAL: a handler's stamp is read outside this transaction.
    // A kind with NO active plugin that gets its first one published
    // between that read and this INSERT is written here at the new
    // version while its event says 0 — milliseconds wide, and only
    // on a kind's first publish (a republish moves an already
    // non-zero stamp nowhere).
    let version = if step.step_plugin_version != 0 {
        step.step_plugin_version
    } else {
        active_plugin_version(&mut **tx, &step.kind).await?
    };
    // ON CONFLICT DO NOTHING for the same reason as the job insert:
    // replay paths (deterministic sim runs) re-emit Steps;
    // update_step_at handles intentional changes. Without this an
    // idempotent retry 500's.
    let result = sqlx::query(
        r#"
        INSERT INTO steps (id, job_id, kind, title, spec_slug, assignee_id, status, sort_order,
                           blocked_by, sign_offs_required, assurance_required, sign_offs, fields,
                           completed_on, metadata, notes, step_plugin_version,
                           embedded_job, created_at, updated_at, became_ready_at,
                           completed_by, completed_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $19,
                -- Born ready IS the ready flip: a step materialized
                -- straight into `ready` (the open-time readiness
                -- pass) became an obligation at this INSERT. The
                -- queue-age lens (2a0b034e) reads this stamp.
                CASE WHEN $7 = 'ready' THEN $19 END,
                $20, $21)
        ON CONFLICT (id) DO NOTHING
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
    .bind(version)
    .bind(step.embedded_job.map(|j| *j.inner().as_uuid()))
    .bind(now)
    .bind(step.completed_by.as_ref().map(ToString::to_string))
    .bind(step.completed_at)
    .execute(&mut **tx)
    .await
    .map_err(|e| JobsError::Storage(e.to_string()))?;
    Ok((result.rows_affected() > 0).then_some(version))
}

/// What admission refuses before it opens a transaction: the first-write
/// keys no body may carry, and a step list its events do not pair with.
/// A short zip would commit rows the log does not hold (the port doc
/// says why that is a rebuild divergence, not an inconvenience).
fn refuse_before_admission(
    job: &Job,
    steps: &[Step],
    step_events: &[boss_core::event::Event],
) -> Result<(), JobsError> {
    crate::block::preserve_deferral(&serde_json::Value::Null, &job.metadata)
        .map_err(JobsError::ImmutableMetadata)?;
    if [
        crate::metadata_immutability::KEY,
        crate::metadata_immutability::GUARDED_KEY,
    ]
    .iter()
    .any(|key| job.metadata.get(key).is_some())
    {
        return Err(JobsError::ImmutableMetadata(
            "first-write bindings are created only by the conditional metadata door".into(),
        ));
    }
    if steps.len() != step_events.len() {
        return Err(JobsError::Storage(format!(
            "create_job_with_steps_at: {} step(s) but {} step event(s) — one \
             STEP_CREATED per step, index-aligned",
            steps.len(),
            step_events.len()
        )));
    }
    Ok(())
}

/// The admission of one packet graph INSIDE the caller's transaction —
/// factored out of `create_job_with_steps_at` so guarded admission
/// (backlog 84a010cb, car 3) writes its child through exactly this
/// statement list, in its own transaction beside the intent's decision.
/// It neither commits nor rolls back: on `AlreadyAdmitted` or an error
/// the caller rolls back, because the birth-subject row this writes
/// first is then the winner's to have written.
async fn admit_graph_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    job: &Job,
    steps: &[Step],
    now: chrono::DateTime<chrono::Utc>,
    job_events: &[boss_core::event::Event],
    step_events: &[boss_core::event::Event],
) -> Result<Admission, JobsError> {
    let (subj_kind, subj_ref) = subject_parts(&job.subject);
    let gate_request = crate::gate_admission::request(job);
    if let Some((branch, _)) = gate_request {
        // A branch-scoped lock also covers a receipt whose gated head
        // differs from the requested head. The occupancy read below
        // runs in a later statement on a fresh READ COMMITTED snapshot.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('jobs.gate_admission'), hashtext($1))")
            .bind(branch)
            .execute(&mut **tx)
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
    }
    // A PACKET IS NEVER ADMITTED ONTO A VERSION BEING DISCARDED
    // (backlog ce8b7d66, part 4; finding E of the review of car
    // 06973644). The route read the version it pins to in another
    // transaction — an experiment admits to its draft candidate —
    // and the discard counts pins under `FOR UPDATE` on that row.
    // Without a lock here the two were unordered: a packet still
    // uncommitted when the discard counted was not counted, and one
    // begun after the discard's delete did not wait for its commit.
    // Either way it landed pinned to a number with no protocol.
    //
    // `FOR KEY SHARE` conflicts with the discard's `FOR UPDATE` and
    // with its DELETE, and with nothing a publish or retire takes
    // (they change `status`, not the key). Taken before any write of
    // this graph, so it is held across every write below: a discard
    // that comes after waits for this commit and then counts this
    // packet. When there is no row — the discard committed while this
    // waited, or the number was never a row at all — the spent-number
    // table says which, read by a fresh statement that sees the
    // discard's commit; only a SPENT number refuses, so a kind outside
    // the registry admits as it always has.
    let row_stands: Option<i32> = sqlx::query_scalar(
        "SELECT version FROM workflows WHERE kind = $1 AND version = $2 FOR KEY SHARE",
    )
    .bind(&job.kind)
    .bind(job.workflow_version)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| JobsError::Storage(e.to_string()))?;
    if row_stands.is_none() {
        let spent: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM workflow_discarded_versions
                            WHERE kind = $1 AND version = $2)",
        )
        .bind(&job.kind)
        .bind(job.workflow_version)
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        if spent {
            return Err(JobsError::VersionDiscarded {
                kind: job.kind.clone(),
                version: job.workflow_version,
            });
        }
    }
    if row_stands.is_some() {
        let schema: serde_json::Value = sqlx::query_scalar(
            "SELECT metadata_schema FROM workflows WHERE kind=$1 AND version=$2",
        )
        .bind(&job.kind)
        .bind(job.workflow_version)
        .fetch_one(&mut **tx)
        .await
        .map_err(|error| JobsError::Storage(error.to_string()))?;
        crate::metadata_immutability::validate_protocol(
            &schema,
            &serde_json::json!({}),
            &job.metadata,
            None,
        )
        .map_err(JobsError::ImmutableMetadata)?;
    }
    // The old id decides for the whole graph before NEW birth validation.
    // Keep its row stable against deletion until this no-op rolls back;
    // concurrent first admissions still race on the unique INSERT below.
    let existing: Option<uuid::Uuid> =
        sqlx::query_scalar("SELECT id FROM jobs WHERE id=$1 FOR KEY SHARE")
            .bind(*job.id.inner().as_uuid())
            .fetch_optional(&mut **tx)
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
    if existing.is_some() {
        return Ok(Admission::AlreadyAdmitted);
    }
    if let Some((branch, head)) = gate_request {
        use crate::gate_admission::{KIND, VERDICT_SLUG, VERDICT_TITLE, occupies};
        type Candidate = (
            uuid::Uuid,
            serde_json::Value,
            Option<serde_json::Value>,
            bool,
        );
        let candidates: Vec<Candidate> = sqlx::query_as(
            "SELECT j.id, j.metadata, v.metadata,
                    COALESCE(v.status IN ('completed', 'skipped'), false)
             FROM jobs j
             LEFT JOIN LATERAL (
                 SELECT s.metadata, s.status FROM steps s
                 WHERE s.job_id = j.id AND (s.spec_slug = $3 OR s.title = $4)
                 ORDER BY COALESCE(s.spec_slug = $3, false) DESC, s.sort_order, s.id
                 LIMIT 1
             ) v ON true
             WHERE j.kind = $1 AND j.status = 'open' AND j.partition = $5
               AND j.metadata->>'branch' = $2
             ORDER BY j.opened_at NULLS FIRST, j.id",
        )
        .bind(KIND)
        .bind(branch)
        .bind(VERDICT_SLUG)
        .bind(VERDICT_TITLE)
        .bind(job.partition.as_str())
        .fetch_all(&mut **tx)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        for (id, metadata, verdict, done) in candidates {
            if occupies(
                &metadata,
                verdict.as_ref().map(|md| (md, done)),
                branch,
                head,
            ) {
                return Err(JobsError::GateRunAlreadyOpen(JobId::from_uuid(id)));
            }
        }
    }
    let (admitted, events) =
        crate::port::admission_birth(job, steps, now, job_events, step_events)?;
    let job = &admitted;
    let job_events = events.as_slice();
    // A packet born naming a run is that run's linked delivery: it
    // takes the run's fence before it writes (backlog ea0b576b).
    let link = job.metadata.get(crate::agent_runs::EDGE_KEY);
    link_run_in_tx(tx, &job.kind, None, link).await?;
    // Birth-by-job subject kinds (`metadata.birth = "job"` in the
    // SubjectKind registry: `workflow`, `custom`) have no domain
    // table — this Job IS the subject's birth record, so its
    // identity row is minted here, in the same transaction as the
    // job insert (Q1 write-through). Domain kinds don't match the
    // WHERE and mint nothing; their identity belongs to the domain
    // write-through, and the existence gate upstream rejects
    // ghosts. The rebuilder's `jobs.job.created` pass reproduces
    // exactly these rows from the log.
    sqlx::query(
        "INSERT INTO subjects (kind, id) \
         SELECT sk.kind, $2 FROM subject_kinds sk \
          WHERE sk.kind = $1 AND sk.retired_at IS NULL \
            AND sk.metadata->>'birth' = 'job' \
         ON CONFLICT (kind, id) DO NOTHING",
    )
    .bind(subj_kind)
    .bind(subj_ref)
    .execute(&mut **tx)
    .await
    .map_err(|e| JobsError::Storage(e.to_string()))?;
    // ON CONFLICT DO NOTHING — re-emission of an existing
    // Job (replay path, deterministic-UUID sim runs) is a
    // no-op rather than a 500. update_job_at is the path for
    // intentional changes; create_job_at represents "make
    // sure this Job exists with its initial state."
    let result = sqlx::query(
        r#"
        INSERT INTO jobs (id, kind, subject_kind, subject_id, title, owner_id,
                          status, priority, opened_on, opened_at, due_on, closed_on, metadata, tags,
                          workflow_version, created_at, updated_at, partition, simulated,
                          priority_number)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $16, $17, $18,
                $19)
        ON CONFLICT (id) DO NOTHING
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
    // The admission instant (backlog 6c2eba00). Written HERE and
    // nowhere else: the UPDATE path leaves the column out, the same way
    // it leaves `partition` out, so a later PUT carrying a different
    // value cannot move when the packet arrived.
    .bind(job.opened_at)
    .bind(job.due_on)
    .bind(job.closed_on)
    .bind(&job.metadata)
    .bind(&job.tags)
    .bind(job.workflow_version)
    .bind(now)
    // Decided once, at ADMISSION (create_job in http/jobs.rs:
    // explicit body value OR sim-chain origin) — and never
    // revisited. The adapter persists the Job it was handed so
    // the row can never disagree with the JOB_CREATED payload
    // recorded beside it; everything downstream (steps, side
    // effects, an operator poking at it later) is in the Job's
    // partition. Both columns are written (expand/contract,
    // 20260915221611): `simulated` is the derived not-real bool an
    // N-1 reader still tests; reads come from `partition`.
    .bind(job.partition.as_str())
    .bind(job.partition.fails_closed())
    .bind(priority_number(job.priority))
    .execute(&mut **tx)
    .await
    .map_err(|e| JobsError::Storage(e.to_string()))?;
    // OUTBOX (phase 2): the caller's events (JOB_CREATED) record
    // with the row — and only when the INSERT actually inserted.
    // The ON CONFLICT replay guard doubles as the event gate: a
    // re-emitted Job (deterministic sim runs) records nothing.
    //
    // AND THE JOB ROW DECIDES FOR THE WHOLE GRAPH (backlog
    // 9d2af748). The steps below carry ids minted fresh by every
    // materialization, so their own guard cannot see a second
    // admission; a job row that did not insert means another
    // admission under this id holds the packet — committed before
    // this INSERT, or committed while it waited on the unique
    // index — and this one writes nothing more.
    if result.rows_affected() == 0 {
        return Ok(Admission::AlreadyAdmitted);
    }
    for event in job_events {
        boss_events::outbox::record_event_in_tx(tx, event)
            .await
            .map_err(JobsError::Storage)?;
    }
    // The materialized graph rides the SAME transaction (backlog
    // f2ba226e): every step row and its STEP_CREATED, or nothing.
    // One statement per step, as `add_step_at` writes it — the
    // definition is shared, the commit is not repeated. A future
    // dropped anywhere in this loop (the client gone, axum
    // dropping the handler) drops the transaction, and sqlx rolls it
    // back when the connection returns to the pool.
    for (step, event) in steps.iter().zip(step_events) {
        if insert_step_in_tx(tx, step, now).await?.is_some() {
            boss_events::outbox::record_event_in_tx(tx, event)
                .await
                .map_err(JobsError::Storage)?;
        }
    }
    Ok(Admission::Admitted)
}

/// THE RUN'S FENCE (backlog ea0b576b, design a0951d90 Q3; dd49f300).
/// A packet naming an agent run under [`crate::agent_runs::EDGE_KEY`] is
/// that run's linked delivery, which the evidence-only acceptance must
/// count as present. The acceptance judges absence under `FOR UPDATE` on
/// the run's row and commits its receipt in that same transaction, so
/// every write that LINKS a packet to a run first takes `FOR SHARE` on
/// the run's row in its own transaction. The two conflict: a link that
/// locks first has committed before the acceptance counts, and one that
/// comes later waits for the receipt and is judged against it. That
/// holds under READ COMMITTED, where the acceptance's count after its
/// lock reads a fresh snapshot; a REPEATABLE READ acceptance would count
/// on the snapshot it took before it waited, and miss the link. Links
/// share the lock, so they never wait on each other; the run's own row
/// updates wait only for a link's short transaction. The acceptance
/// ([`accept_evidence_receipt_in`]) locks its parent packet, then the
/// run, and reads the run's links without a row lock, so every writer
/// keeps the order (packet row, then run row) and none can cycle. A value
/// that is not a run id, or names no row, fences nothing: no run can be
/// accepted against it.
///
/// AND A RECEIPT THAT COMMITTED FIRST REFUSES THE LINK (dd49f300,
/// `decided_2026_12_16`), judged by
/// [`crate::agent_runs::evidence_only::admit_delivery_link`] on the run's
/// evidence terminal, read after the fence. That read needs the snapshot
/// after the wait as the acceptance's count does, so a writer that links
/// begins with [`LINK_WRITER_BEGIN`]. It takes no step lock: the fence
/// already holds the acceptance out, and the step doors refuse any other
/// completion of that terminal. `before` is the link the packet already carried.
async fn link_run_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    packet_kind: &str,
    before: Option<&serde_json::Value>,
    link: Option<&serde_json::Value>,
) -> Result<(), JobsError> {
    use crate::agent_runs::evidence_only::{EVIDENCE_TERMINAL, admit_delivery_link, linked_run};

    let Some(run) = linked_run(link) else {
        return Ok(());
    };
    let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM jobs WHERE id = $1 FOR SHARE")
        .bind(*run.inner().as_uuid())
        .fetch_optional(&mut **tx)
        .await
        .map_err(|error| JobsError::Storage(error.to_string()))?;
    if kind.as_deref() != Some(crate::agent_budget::RUN_KIND) {
        return Ok(());
    }
    let terminal = sqlx::query_as::<_, VersionedStepRow>(&format!(
        "{VERSIONED_STEP_SELECT} WHERE job_id = $1 AND spec_slug = $2"
    ))
    .bind(*run.inner().as_uuid())
    .bind(EVIDENCE_TERMINAL)
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| JobsError::Storage(error.to_string()))?
    .into_iter()
    .map(|row| row_to_step(row.step))
    .collect::<Result<Vec<_>, _>>()?;
    admit_delivery_link(packet_kind, before, link, &terminal).map_err(Box::new)?;
    Ok(())
}

/// How a transaction that may link a packet to a run begins: named, not
/// left to the server's default, for the read after the run's fence (see
/// [`link_run_in_tx`]).
const LINK_WRITER_BEGIN: &str = "BEGIN ISOLATION LEVEL READ COMMITTED";

/// [`JobsRepository::accept_evidence_receipt_at`] inside `tx`, which must
/// be READ COMMITTED (see [`link_run_in_tx`]). Any answer but
/// `Accepted`, and any `Err`, is the caller's to roll back.
async fn accept_evidence_receipt_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    request: &crate::agent_runs::evidence_only::AcceptanceRequest,
    stamp: &boss_core::publisher::EventStamp,
) -> Result<crate::agent_runs::evidence_only::Acceptance, JobsError> {
    use crate::agent_runs::evidence_only::{
        Acceptance, PrepareReceiptError, decide_acceptance, recorded_acceptance,
    };

    // A run is no parent of itself, and would be locked in two modes.
    if request.parent_job == request.run {
        return Ok(Acceptance::Refused(
            PrepareReceiptError::ParentClaimMismatch,
        ));
    }
    // The table modes first, jobs then steps, as the step write takes
    // them; then rows: the parent packet, the run, the parent's step,
    // the run's steps. The parent's locks are shared: it is judged and
    // held still, never written.
    for table in ["jobs", "steps"] {
        sqlx::query(&format!("LOCK TABLE {table} IN ROW EXCLUSIVE MODE"))
            .execute(&mut **tx)
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
    }
    let parent = job_locked(tx, &request.parent_job, "FOR SHARE").await?;
    let run = job_locked(tx, &request.run, "FOR UPDATE")
        .await?
        .ok_or(JobsError::NotFound(request.run))?;
    let parent_step = sqlx::query_as::<_, VersionedStepRow>(&format!(
        "{VERSIONED_STEP_SELECT} WHERE id = $1 FOR SHARE"
    ))
    .bind(*request.parent_step.inner().as_uuid())
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| JobsError::Storage(error.to_string()))?
    .map(|row| row_to_step(row.step))
    .transpose()?;
    let steps = all_steps_locked(tx, &request.run, "FOR UPDATE").await?;
    if let Some(answer) = recorded_acceptance(request, &steps) {
        return Ok(answer);
    }
    crate::recovery_hold::admit_completion(&run.metadata, stamp.timestamp)?;
    let workflow = crate::registry::workflow_version_in(&mut **tx, &run.kind, run.workflow_version)
        .await
        .map_err(|error| JobsError::Storage(error.to_string()))?;
    let delivery = delivery_counts_in(tx, &run).await?.judge(&run);
    let write = match decide_acceptance(
        request,
        &run,
        workflow.as_ref(),
        &steps,
        parent.as_ref().zip(parent_step.as_ref()),
        delivery.evidence,
        stamp,
    ) {
        Ok(write) => write,
        Err(answer) => return Ok(answer),
    };
    for step in &write.steps {
        complete_accepted_step_in(tx, step, stamp.timestamp).await?;
    }
    Ok(Acceptance::Accepted(write.receipt))
}

/// Count the run's delivery in `tx`, so after the run's lock. A read that
/// fails leaves every source unread, which refuses: the savepoint keeps
/// `tx` answerable, and gives back the budget's statement timeouts.
async fn delivery_counts_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    run: &Job,
) -> Result<crate::agent_runs::evidence_only::DeliveryCounts, JobsError> {
    use crate::agent_runs::evidence_only::{DELIVERY_READ_BUDGET, DeliveryCounts};

    let storage = |error: sqlx::Error| JobsError::Storage(error.to_string());
    let budget = boss_events::statement_budget::StatementBudget::until(
        tokio::time::Instant::now() + DELIVERY_READ_BUDGET,
    );
    let mut read = sqlx::Connection::begin(&mut **tx).await.map_err(storage)?;
    let counts: Result<DeliveryCounts, String> = async {
        budget.refresh(&mut read).await?;
        let car_history = boss_events::tail_http::count_jobs_in_builder_history_on(
            &mut read,
            crate::regions::CAR_KIND,
            &run.id,
            run.partition,
        )
        .await?;
        let mut linked = [0_i64; 2];
        for (count, kind) in linked
            .iter_mut()
            .zip([crate::regions::CAR_KIND, crate::regions::GATE_RUN_KIND])
        {
            budget.refresh(&mut read).await?;
            *count = sqlx::query_scalar(
                "SELECT count(*) FROM jobs WHERE kind = $1 AND partition = $2 AND metadata @> $3",
            )
            .bind(kind)
            .bind(run.partition.as_str())
            .bind(serde_json::json!({ crate::agent_runs::EDGE_KEY: run.id }))
            .fetch_one(&mut *read)
            .await
            .map_err(|error| error.to_string())?;
        }
        let [cars, gate_runs] = linked.map(Some);
        Ok(DeliveryCounts {
            cars,
            car_history,
            gate_runs,
        })
    }
    .await;
    read.rollback().await.map_err(storage)?;
    Ok(counts.unwrap_or_else(|error| {
        tracing::warn!(run = %run.id, %error, "evidence receipt: the run's delivery sources were not read");
        DeliveryCounts::default()
    }))
}

/// Write one step the acceptance decided, over the row it was judged on:
/// `tx` holds that row `FOR UPDATE`. Its events and the release of what
/// it held are recorded as the step write records them.
async fn complete_accepted_step_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    step: &crate::agent_runs::evidence_only::CompletedStep,
    now: DateTime<Utc>,
) -> Result<(), JobsError> {
    let (before, after) = (&step.before, &step.after);
    preserve_first_records(tx, &after.id, &after.metadata).await?;
    let stored = sqlx::query_as::<_, VersionedStepRow>(
        "UPDATE steps SET status = 'completed', metadata = $2, completed_on = $3,
                completed_by = $4, completed_at = $5, updated_at = $6
          WHERE id = $1 AND status NOT IN ('completed', 'skipped')
         RETURNING id, job_id, kind, title, spec_slug, assignee_id, status, sort_order,
                blocked_by, sign_offs_required, assurance_required, sign_offs, fields,
                completed_on, metadata, notes, step_plugin_version, embedded_job, completed_by,
                completed_at, xmin::text::bigint AS row_version",
    )
    .bind(*after.id.inner().as_uuid())
    .bind(&after.metadata)
    .bind(after.completed_on)
    .bind(after.completed_by.as_ref().map(ToString::to_string))
    .bind(after.completed_at)
    .bind(now)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| JobsError::Storage(error.to_string()))?
    .ok_or_else(|| JobsError::Storage(format!("step {} moved under its row lock", after.id)))?;
    let mut stored = row_to_step(stored.step)?;
    if after.sign_offs != before.sign_offs {
        write_sign_offs(tx, after).await?;
        stored.sign_offs.clone_from(&after.sign_offs);
    }
    let events = crate::flow_resources::stored_exit_events(&step.events, after, &stored)?;
    for event in &events {
        crate::packet_budget::admit(event, true).map_err(JobsError::OverBudget)?;
        boss_events::outbox::record_event_in_tx(tx, event)
            .await
            .map_err(JobsError::Storage)?;
    }
    crate::flow_resources_pg::release(tx, before, &stored, &events, false).await
}

/// One job row read under a row lock (`mode` is `FOR UPDATE` or `FOR
/// SHARE`); `None` when no row has the id.
async fn job_locked(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: &JobId,
    mode: &str,
) -> Result<Option<Job>, JobsError> {
    let row = sqlx::query_as::<_, JobRow>(&format!("{JOB_BY_ID_QUERY} {mode}"))
        .bind(*id.inner().as_uuid())
        .fetch_optional(&mut **tx)
        .await
        .map_err(|error| JobsError::Storage(error.to_string()))?;
    Ok(row.map(row_to_job))
}

/// The steps of `job` whose slug is one of `slugs`, in id order, under a
/// row lock.
async fn steps_locked(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    job: &JobId,
    slugs: &[String],
    mode: &str,
) -> Result<Vec<Step>, JobsError> {
    let rows = sqlx::query_as::<_, VersionedStepRow>(&format!(
        "{VERSIONED_STEP_SELECT} WHERE job_id = $1 AND spec_slug = ANY($2) ORDER BY id {mode}"
    ))
    .bind(*job.inner().as_uuid())
    .bind(slugs)
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| JobsError::Storage(error.to_string()))?;
    rows.into_iter().map(|row| row_to_step(row.step)).collect()
}

/// Every step of `job`, in id order, under a row lock.
async fn all_steps_locked(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    job: &JobId,
    mode: &str,
) -> Result<Vec<Step>, JobsError> {
    let rows = sqlx::query_as::<_, VersionedStepRow>(&format!(
        "{VERSIONED_STEP_SELECT} WHERE job_id = $1 ORDER BY id {mode}"
    ))
    .bind(*job.inner().as_uuid())
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| JobsError::Storage(error.to_string()))?;
    rows.into_iter().map(|row| row_to_step(row.step)).collect()
}

/// Admit a station's frame inside the caller's transaction, so it can
/// commit with a hand-off or a routed return.
async fn admit_station_frame_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    job_id: &JobId,
    station_id: &str,
    push_id: uuid::Uuid,
    stamp: &boss_core::publisher::EventStamp,
) -> Result<Option<crate::station_frames::FramePushed>, JobsError> {
    use crate::events::{STATION_FRAME_PUSHED, STEP_CREATED, step_state_payload};
    use crate::station_frames::{FramePushed, plan_admission};
    use crate::step_registry::{Completion, StepRegistry};

    if push_id.is_nil() {
        return Err(JobsError::SelectionConflict(
            "a station frame requires a nonempty push id".into(),
        ));
    }
    // The job lock serializes this job's admissions and fences step
    // INSERTs through their job foreign key. Look for a prior receipt
    // before reading today's declaration, in one snapshot spanning
    // the outbox (pending delivery) and audit (after outbox cleanup).
    let job = job_locked(tx, job_id, "FOR UPDATE")
        .await?
        .ok_or(JobsError::NotFound(*job_id))?;
    let records: Vec<(DateTime<Utc>, String, String, serde_json::Value)> = sqlx::query_as(
        "SELECT timestamp, source, kind, payload FROM audit_log WHERE event_id = $1
         UNION
         SELECT timestamp, source, kind, payload FROM event_outbox WHERE event_id = $1",
    )
    .bind(push_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| JobsError::Storage(error.to_string()))?;
    if !records.is_empty() {
        let [(_, source, kind, payload)] = records.as_slice() else {
            return Err(JobsError::Storage(format!(
                "conflicting station frame push records for {push_id}"
            )));
        };
        if source == "jobs" && kind == STATION_FRAME_PUSHED {
            let frame: FramePushed = serde_json::from_value(payload.clone())
                .map_err(|error| JobsError::Storage(error.to_string()))?;
            if frame.job_id == *job_id && frame.station == station_id {
                return Ok(Some(frame));
            }
        }
        return Err(JobsError::SelectionConflict(
            "the station frame push id already names another acceptance".into(),
        ));
    }

    let station = crate::stations::lock_active_by_id(tx, station_id)
        .await
        .map_err(|error| match error {
            crate::stations::StationError::Storage(message) => JobsError::Storage(message),
            other => JobsError::SelectionConflict(other.to_string()),
        })?;
    let workflow = match station.admission_kind() {
        Some(kind) => crate::registry::active_workflow_in(&mut **tx, kind, true)
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?,
        None => None,
    };
    let types = StepRegistry::v1();
    for (kind, step) in workflow
        .iter()
        .flat_map(|workflow| workflow.steps.iter().map(|step| (&workflow.kind, step)))
    {
        if types
            .get(&step.kind)
            .is_some_and(|kind| kind.completion == Completion::AutoOnMaterialize)
        {
            // The outer packet's creation trigger cannot serve as
            // evidence of this station's acceptance (074cb7c8).
            return Err(JobsError::SelectionConflict(format!(
                "station admission workflow {kind} has trigger {}; a frame trigger needs admission provenance",
                step.title,
            )));
        }
    }
    let existing = all_steps_locked(tx, job_id, "FOR SHARE").await?;
    validate_station_frame_history_in(tx, *job_id, &existing).await?;
    let mut index = 0_u32;
    let Some(plan) = plan_admission(
        &station,
        workflow.as_ref(),
        &job,
        &existing,
        stamp.timestamp,
        || {
            let id = uuid::Uuid::new_v5(&push_id, &index.to_be_bytes());
            index += 1;
            StepId::from_uuid(id)
        },
    )
    .map_err(|error| JobsError::SelectionConflict(error.to_string()))?
    else {
        return Ok(None);
    };

    let stamp = stamp.clone().with_partition(job.partition);
    let mut push = plan
        .frame
        .event(&stamp)
        .map_err(|error| JobsError::Storage(error.to_string()))?;
    if push.source != "jobs" {
        return Err(JobsError::SelectionConflict(
            "a station frame push must be recorded by the jobs service".into(),
        ));
    }
    push.id = push_id;
    crate::packet_budget::admit(&push, true).map_err(JobsError::OverBudget)?;
    for mut step in plan.steps {
        step.step_plugin_version = insert_step_in_tx(tx, &step, stamp.timestamp)
            .await?
            .ok_or_else(|| JobsError::Storage(format!("frame step {} already exists", step.id)))?;
        let event = stamp.event(STEP_CREATED, step_state_payload(&step));
        crate::packet_budget::admit(&event, true).map_err(JobsError::OverBudget)?;
        boss_events::outbox::record_event_in_tx(tx, &event)
            .await
            .map_err(JobsError::Storage)?;
    }
    boss_events::outbox::record_event_in_tx(tx, &push)
        .await
        .map_err(JobsError::Storage)?;
    Ok(Some(plan.frame))
}

async fn route_return_to_child_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    popped: &crate::station_frames::FramePopped,
    pop_id: uuid::Uuid,
    stamp: &boss_core::publisher::EventStamp,
) -> Result<(), JobsError> {
    let Some(route) = &popped.parent_route else {
        return Ok(());
    };
    let crate::station_routes::ReturnRoute::Child { station } = &route.destination else {
        return Ok(());
    };

    // A publication records authority for its declaration at publication
    // time. Hold the current destination row through admission so a move
    // or a newly declared boundary cannot change that judgement (aae79d4d).
    let target = crate::stations::lock_active_by_id(tx, station)
        .await
        .map_err(|error| match error {
            crate::stations::StationError::Storage(message) => JobsError::Storage(message),
            other => JobsError::SelectionConflict(other.to_string()),
        })?;
    if target.parent.as_deref() != Some(route.parent.as_str()) {
        return Err(JobsError::SelectionConflict(format!(
            "routed station {station} is no longer a child of {}",
            route.parent
        )));
    }
    // A route into a protected destination admits only when David's
    // release of the pinned publication approved that destination under
    // the mark it carries now (D9(d)). A boundary declared or changed
    // after his release is a judgement he did not make, and stays held.
    if let Some(mark) = target.trust_boundary {
        let released = crate::stations::released_destinations_in(tx, route.publication)
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
        if released.get(station.as_str()) != Some(&mark) {
            return Err(JobsError::SelectionConflict(format!(
                "routed station {station} declares trust boundary {mark:?}; admission is held \
                 for David"
            )));
        }
    }

    let push_id = crate::station_frames::routed_push_id(pop_id);
    if admit_station_frame_in_tx(tx, &popped.job_id, station, push_id, stamp)
        .await?
        .is_none()
    {
        return Err(JobsError::SelectionConflict(format!(
            "routed station {station} has no active admission protocol"
        )));
    }
    Ok(())
}

/// What one frame's return came to, inside the caller's transaction.
enum FrameReturn {
    /// The step is no frame's terminal.
    NoTerminal,
    /// Popped now, or by an earlier delivery of the same return.
    Returned(crate::station_frames::FramePopped),
    /// The frame stands, as `why` says: its contract's packet `fields` are
    /// missing, or, with none named, the packet would be in two places
    /// (design 5ecfe669). Nothing was written.
    Held {
        frame: uuid::Uuid,
        station: String,
        terminal: Box<Step>,
        outcome: String,
        fields: Vec<String>,
        why: String,
    },
}

/// Write the packet a returning frame's duty named a duplicate onto the
/// packet it matches ([`crate::duplicate_fold`]), in the return's own
/// transaction: both stand or neither does, and a retry reads the
/// recorded pop before it gets here. The match may have closed since the
/// duty was judged, and is evidence of the same fact then.
///
/// The match's row is locked after this packet's. Two packets folded into
/// each other at once can deadlock; the database ends one return, which
/// wrote nothing, and its re-send finishes it.
async fn fold_duplicate_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    job: &Job,
    frame: &crate::station_frames::StationFrame,
    spec: &crate::registry::WorkflowSpec,
    steps: &[Step],
    stamp: &boss_core::publisher::EventStamp,
) -> Result<(), JobsError> {
    use crate::duplicate_fold;

    let refused = |why: String| {
        JobsError::SelectionConflict(format!(
            "station frame {} was not returned: {why}",
            frame.id
        ))
    };
    if !duplicate_fold::declared(spec).map_err(refused)? {
        return Ok(());
    }
    let Some(duty) = steps.iter().find(|step| {
        frame.admitted.step_ids.contains(&step.id)
            && step.spec_slug.as_deref() == Some(duplicate_fold::DUTY)
            && step.status == StepStatus::Completed
    }) else {
        return Ok(());
    };
    let Some(original) = duplicate_fold::matched(duty).map_err(refused)? else {
        return Ok(());
    };
    let mut original = job_locked(tx, &original, "FOR UPDATE")
        .await?
        .ok_or_else(|| refused(format!("no packet {original} holds the evidence")))?;
    let patch =
        duplicate_fold::folded_onto(&original.metadata, job, frame, duty).map_err(refused)?;
    let Some(metadata) = original.metadata.as_object_mut() else {
        return Err(refused(format!(
            "packet {}'s metadata is no object",
            original.id
        )));
    };
    metadata.extend(patch.clone());
    // The list is bounded, so it is charged to the reserve a packet's
    // transitions keep: this packet's return does not wait on the size
    // of another.
    let event = stamp.event(
        crate::events::JOB_UPDATED,
        serde_json::to_value(&original).map_err(|e| JobsError::Storage(e.to_string()))?,
    );
    crate::packet_budget::admit(&event, false).map_err(JobsError::OverBudget)?;
    sqlx::query("UPDATE jobs SET metadata = metadata || $2::jsonb, updated_at = $3 WHERE id = $1")
        .bind(*original.id.inner().as_uuid())
        .bind(serde_json::Value::Object(patch))
        .bind(stamp.timestamp)
        .execute(&mut **tx)
        .await
        .map_err(|error| JobsError::Storage(error.to_string()))?;
    boss_events::outbox::record_event_in_tx(tx, &event)
        .await
        .map_err(JobsError::Storage)
}

/// Write a step readiness moved out of `pending`, with the events a
/// promotion leaves, in the caller's transaction. A row no longer pending
/// was settled by a later write of the same transaction, and stands.
async fn write_promotion_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    job: &Job,
    step: &Step,
    stamp: &boss_core::publisher::EventStamp,
) -> Result<(), JobsError> {
    use crate::events::{STEP_UPDATED, step_ready_marker, step_state_payload};

    let written = sqlx::query(
        "UPDATE steps SET status = $2, updated_at = $3,
                became_ready_at = COALESCE(became_ready_at, CASE WHEN $2 = 'ready' THEN $3 END)
          WHERE id = $1 AND status = 'pending'",
    )
    .bind(*step.id.inner().as_uuid())
    .bind(step_status_str(step.status))
    .bind(stamp.timestamp)
    .execute(&mut **tx)
    .await
    .map_err(|error| JobsError::Storage(error.to_string()))?;
    if written.rows_affected() == 0 {
        return Ok(());
    }
    let mut events = vec![stamp.event(STEP_UPDATED, step_state_payload(step))];
    if step.status == StepStatus::Ready && !step.kind.is_empty() {
        events.push(step_ready_marker(stamp, job, step));
    }
    for event in &events {
        crate::packet_budget::admit(event, true).map_err(JobsError::OverBudget)?;
        boss_events::outbox::record_event_in_tx(tx, event)
            .await
            .map_err(JobsError::Storage)?;
    }
    Ok(())
}

/// Return the frame `terminal_step_id` completed, and apply its parent's
/// route, inside the caller's transaction: a `return` route returns the
/// parent's own frame through this same function. Any `Err` leaves writes
/// the caller must roll back.
async fn return_frame_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    job_id: &JobId,
    terminal_step_id: StepId,
    stamp: &boss_core::publisher::EventStamp,
) -> Result<FrameReturn, JobsError> {
    use crate::events::{STEP_UPDATED, step_state_payload};

    // The packet lock serializes this return with admissions and with
    // any other return; the step rows are locked for the skips below.
    let job = job_locked(tx, job_id, "FOR UPDATE")
        .await?
        .ok_or(JobsError::NotFound(*job_id))?;
    let mut steps = all_steps_locked(tx, job_id, "FOR UPDATE").await?;
    let (history, frames) = station_frame_history_in(tx, *job_id, &steps).await?;
    let Some(frame) = frames
        .iter()
        .find(|frame| frame.admitted.step_ids.contains(&terminal_step_id))
    else {
        // The packet's own step, or a step of no frame.
        return Ok(FrameReturn::NoTerminal);
    };
    let admitted = &frame.admitted;
    let spec = frame_protocol_in(tx, frame).await?;
    // Admission records the frame's step IDs in its workflow's order.
    let position = admitted
        .step_ids
        .iter()
        .position(|id| *id == terminal_step_id)
        .unwrap_or_default();
    if spec
        .steps
        .get(position)
        .is_none_or(|spec_step| spec_step.terminal.is_none())
    {
        return Ok(FrameReturn::NoTerminal);
    }
    if let Some(recorded) = &frame.returned {
        return if recorded.returned.terminal_step_id == terminal_step_id {
            Ok(FrameReturn::Returned(recorded.returned.clone()))
        } else {
            Err(JobsError::SelectionConflict(format!(
                "station frame {} already returned `{}` through step {}; step {terminal_step_id} \
                 cannot return it again",
                frame.id, recorded.returned.outcome, recorded.returned.terminal_step_id
            )))
        };
    }
    if let Some(top) = frames.iter().rfind(|open| open.returned.is_none())
        && top.id != frame.id
    {
        return Err(JobsError::SelectionConflict(format!(
            "station frame {} cannot return while frame {} (admitted at {} after it) is still open",
            frame.id, top.id, top.admitted.station
        )));
    }
    let terminal_status = steps
        .iter()
        .find(|step| step.id == terminal_step_id)
        .map(|step| step.status)
        .ok_or(JobsError::StepNotFound(terminal_step_id))?;
    if terminal_status != StepStatus::Completed {
        return Err(JobsError::SelectionConflict(format!(
            "step {terminal_step_id} is {terminal_status:?}; only a completed terminal returns \
             its frame"
        )));
    }

    // The frame's other open steps are moot once one terminal
    // completed, as a packet's are when it closes; they are skipped
    // here, before the planner judges the frame whole.
    let stamp = stamp.clone().with_partition(job.partition);
    let in_frame: std::collections::HashSet<_> = admitted.step_ids.iter().copied().collect();
    let mut events = Vec::new();
    for step in steps.iter_mut().filter(|step| {
        in_frame.contains(&step.id)
            && matches!(
                step.status,
                StepStatus::Pending | StepStatus::Ready | StepStatus::Active
            )
    }) {
        step.status = StepStatus::Skipped;
        let event = stamp.event(STEP_UPDATED, step_state_payload(step));
        crate::packet_budget::admit(&event, true).map_err(JobsError::OverBudget)?;
        events.push((step.id, event));
    }
    // THE CONTRACT'S FIELDS COME FROM THEIR PRODUCERS (dbcc0fed, D9(b)):
    // each completed step of this frame that `metadata.packet_outputs`
    // names copies its required evidence onto the packet here, under
    // the locks the pop holds, so the planner below judges the packet
    // as it will stand and a refusal takes the write back with it.
    // The outputs and the judgements run in a SAVEPOINT: a refusal for
    // missing contract fields, or a hold, takes the outputs back and
    // leaves the transaction able to record the wait (dbcc0fed clause 4).
    let mut attempt = sqlx::Connection::begin(&mut **tx)
        .await
        .map_err(|error| JobsError::Storage(error.to_string()))?;
    let job = packet_outputs_in(
        &mut attempt,
        job,
        (&history, &frames),
        &spec,
        &steps,
        &in_frame,
        &stamp,
    )
    .await
    .map_err(|error| match error {
        JobsError::SelectionConflict(why) => JobsError::SelectionConflict(format!(
            "station frame {} was not returned: {why}",
            frame.id
        )),
        other => other,
    })?;
    let judged =
        crate::station_returns::judge_frame_return(&job, &frames, &spec, &steps, terminal_step_id);
    let mut popped = match judged {
        Ok(popped) => popped,
        // The frame stays, and nothing is skipped, popped or output. The
        // caller says where the wait is recorded.
        Err(crate::station_returns::ReturnRefusal::MissingFields { outcome, fields }) => {
            attempt
                .rollback()
                .await
                .map_err(|error| JobsError::Storage(error.to_string()))?;
            let why = crate::station_returns::ReturnRefusal::MissingFields {
                outcome: outcome.clone(),
                fields: fields.clone(),
            }
            .to_string();
            return Ok(FrameReturn::Held {
                frame: frame.id,
                station: admitted.station.clone(),
                terminal: steps
                    .into_iter()
                    .find(|step| step.id == terminal_step_id)
                    .map(Box::new)
                    .ok_or(JobsError::StepNotFound(terminal_step_id))?,
                outcome,
                fields,
                why,
            });
        }
        Err(other) => {
            return Err(JobsError::SelectionConflict(format!(
                "station frame {} was not returned: {other}",
                frame.id
            )));
        }
    };
    // The stack identifies the enclosing station for a nested return
    // (aae79d4d). Pin its verified publication and decision with the
    // pop so a retry does not resolve the same outcome against a
    // different declaration. The parent's routing lock is held from this
    // read to the commit, so a publication in flight is either read here
    // or finds this return's wait already recorded (e8ff389d).
    let enclosing = frames
        .iter()
        .rev()
        .filter(|frame| frame.returned.is_none())
        .nth(1);
    if let Some(parent) = enclosing.map(|frame| &frame.admitted.station) {
        crate::stations::lock_routing_for_return(&mut attempt, parent)
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
    }
    if let Some(parent) = enclosing.map(|frame| &frame.admitted.station)
        && let Some((publication, routes)) = crate::stations::live_routing_in(&mut attempt, parent)
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?
    {
        let destination = routes
            .resolve_return(parent, &admitted.station, &popped.outcome)
            .map_err(JobsError::Storage)?;
        popped.parent_route = Some(crate::station_frames::FrameParentRoute {
            parent: parent.clone(),
            publication,
            version: routes.version,
            destination,
        });
    }
    let pop = popped
        .event(&stamp)
        .map_err(|error| JobsError::Storage(error.to_string()))?;
    crate::packet_budget::admit(&pop, true).map_err(JobsError::OverBudget)?;

    // THE PARENT RESUMES ON THE OUTCOME (074cb7c8): the hand-off step
    // that admitted this frame, found by the push id its own id
    // derives, completes in this transaction with the outcome in
    // `returned`. A frame admitted by no hand-off has none.
    let hand_off = steps
        .iter()
        .find(|step| {
            step.kind == crate::station_frames::AT_STATION
                && crate::station_frames::hand_off_push_id(step.id) == frame.id
                && !matches!(step.status, StepStatus::Completed | StepStatus::Skipped)
        })
        .cloned()
        .map(|mut step| {
            step.status = StepStatus::Completed;
            step.completed_on = Some(stamp.timestamp.date_naive());
            step.completed_at = Some(stamp.timestamp);
            step.completed_by = Some(stamp.actor().clone());
            if let serde_json::Value::Object(map) = &mut step.metadata {
                use crate::station_frames::{
                    HAND_OFF_FRAME_ID, HAND_OFF_RETURNED, HAND_OFF_RETURNED_AT,
                };
                map.insert(HAND_OFF_RETURNED.into(), popped.outcome.clone().into());
                map.insert(HAND_OFF_FRAME_ID.into(), frame.id.to_string().into());
                map.insert(
                    HAND_OFF_RETURNED_AT.into(),
                    stamp.timestamp.to_rfc3339().into(),
                );
            }
            step
        });
    // HELD ONLY WHERE IT WOULD BE IN TWO PLACES (design 5ecfe669, which
    // replaces the answer to 6faf5509). The route claims this return and
    // the hand-off resumes on it. A hand-off that starts no other step of
    // the parent, but for the ending a `return` route itself takes, leaves
    // the packet where the route sends it; one that does holds the return,
    // and the caller records why.
    //
    // What the hand-off moves is judged ONCE, here, on the packet, frame
    // and steps these locks hold, and written below when the return stands
    // (backlog e5c22ea7). The step door judged it a second time from the
    // copy of the packet it had read before its own write, so a field that
    // changed in between was routed on one value and started on the other.
    let resuming = match (&hand_off, enclosing) {
        (Some(step), Some(parent)) => {
            Some((step, parent, frame_protocol_in(&mut attempt, parent).await?))
        }
        _ => None,
    };
    let left = match &resuming {
        Some((step, parent, protocol)) => Some((
            step,
            protocol,
            crate::station_returns::moved_by_resuming(
                &job,
                parent,
                protocol,
                &steps,
                step,
                crate::station_frames::LastReturn {
                    station: admitted.station.clone(),
                    outcome: popped.outcome.clone(),
                },
            )
            .map_err(JobsError::Storage)?,
        )),
        None => None,
    };
    if let (Some(route), Some((step, protocol, left))) = (&popped.parent_route, &left) {
        let moves = match &route.destination {
            crate::station_routes::ReturnRoute::Child { station } => {
                Some(format!("sends outcome `{}` to {station}", popped.outcome))
            }
            crate::station_routes::ReturnRoute::ReturnToEnclosingStation { returns_as } => {
                Some(format!(
                    "returns outcome `{}` to the enclosing station as `{returns_as}`",
                    popped.outcome
                ))
            }
            crate::station_routes::ReturnRoute::Unrouted => None,
        };
        if let Some(moves) = moves {
            let taken = left
                .ending_taken(&job, protocol, &route.destination)
                .map_err(JobsError::Storage)?;
            let started: Vec<&str> = left
                .moved
                .iter()
                .filter(|step| step.status == StepStatus::Ready && taken != Some(step.id))
                .map(|step| step.spec_slug.as_deref().unwrap_or(&step.title))
                .collect();
            if !started.is_empty() {
                attempt
                    .rollback()
                    .await
                    .map_err(|error| JobsError::Storage(error.to_string()))?;
                let why = format!(
                    "the packet would be in two places: `{}` routing v{} {moves}, and completing \
                     hand-off step {} on the same return would start `{}` at `{}` (5ecfe669)",
                    route.parent,
                    route.version,
                    step.id,
                    started.join("`, `"),
                    route.parent
                );
                return Ok(FrameReturn::Held {
                    frame: frame.id,
                    station: admitted.station.clone(),
                    terminal: steps
                        .iter()
                        .find(|step| step.id == terminal_step_id)
                        .cloned()
                        .map(Box::new)
                        .ok_or(JobsError::StepNotFound(terminal_step_id))?,
                    outcome: popped.outcome,
                    fields: Vec::new(),
                    why,
                });
            }
        }
    }
    attempt
        .commit()
        .await
        .map_err(|error| JobsError::Storage(error.to_string()))?;
    // ITS COMPLETION IS A COMPLETION (backlog 7a49a749, the landed
    // review of d12a3b84): the state event, then the markers every
    // completer records — `jobs.step.completed` and
    // `step.done.at-station`, from the step door's own builder — so a
    // returned hand-off reaches the `step.done` rules and the
    // completion handlers as any completed step does. Only this first
    // return records them: a retry reads the recorded pop above and
    // writes nothing.
    let resumed = match &hand_off {
        Some(step) => {
            let mut resumed = vec![stamp.event(STEP_UPDATED, step_state_payload(step))];
            resumed.extend(crate::events::step_completion_markers(
                &stamp,
                Some(&job),
                step,
                None,
            ));
            for event in &resumed {
                crate::packet_budget::admit(event, true).map_err(JobsError::OverBudget)?;
            }
            resumed
        }
        None => Vec::new(),
    };

    for (id, event) in &events {
        sqlx::query(
            "UPDATE steps SET status = 'skipped', updated_at = $2
              WHERE id = $1 AND status IN ('pending', 'ready', 'active')",
        )
        .bind(*id.inner().as_uuid())
        .bind(stamp.timestamp)
        .execute(&mut **tx)
        .await
        .map_err(|error| JobsError::Storage(error.to_string()))?;
        boss_events::outbox::record_event_in_tx(tx, event)
            .await
            .map_err(JobsError::Storage)?;
    }
    boss_events::outbox::record_event_in_tx(tx, &pop)
        .await
        .map_err(JobsError::Storage)?;
    fold_duplicate_in(tx, &job, frame, &spec, &steps, &stamp).await?;
    // Replay must see the old frame leave before the next frame arrives.
    // A failed admission rolls the pop, packet outputs and skips back.
    route_return_to_child_in_tx(tx, &popped, pop.id, &stamp).await?;
    // This frame's return ends the waits that named it: a `return`
    // route held at it (aae79d4d) left one on the child's terminal.
    for waited in steps.iter().filter(|step| {
        step.metadata
            .get(crate::station_returns::HELD_FOR_PARENT_ROUTE)
            .and_then(|wait| wait.get("frame"))
            == Some(&serde_json::json!(frame.id))
    }) {
        let mut ended = waited.clone();
        if let serde_json::Value::Object(map) = &mut ended.metadata {
            map.remove(crate::station_returns::HELD_FOR_PARENT_ROUTE);
        }
        write_terminal_metadata_in(tx, &ended, &stamp).await?;
    }
    if let Some(step) = &hand_off {
        sqlx::query(
            "UPDATE steps SET status = 'completed', metadata = $2, completed_on = $3,
                    completed_at = $4, completed_by = $5, updated_at = $4
              WHERE id = $1 AND status NOT IN ('completed', 'skipped')",
        )
        .bind(*step.id.inner().as_uuid())
        .bind(&step.metadata)
        .bind(step.completed_on)
        .bind(stamp.timestamp)
        .bind(step.completed_by.as_ref().map(ToString::to_string))
        .execute(&mut **tx)
        .await
        .map_err(|error| JobsError::Storage(error.to_string()))?;
        for event in &resumed {
            boss_events::outbox::record_event_in_tx(tx, event)
                .await
                .map_err(JobsError::Storage)?;
        }
    }
    let held = apply_return_route_in_tx(tx, &popped, &stamp).await?;
    // After the route: a `return` row may just have returned the parent's
    // own frame, which skipped whatever it left open.
    for step in left.iter().flat_map(|(_, _, left)| &left.moved) {
        write_promotion_in(tx, &job, step, &stamp).await?;
    }
    // The wait for a return contract ends with the pop. If the
    // parent's published routes did not match, or its `return` row
    // could not return the parent, the completed terminal names that
    // different wait in the same transaction (aae79d4d). So does one
    // whose parent has no published routes and which no hand-off resumed:
    // the packet stands there either way (e8ff389d).
    let unpublished = enclosing.filter(|_| popped.parent_route.is_none() && hand_off.is_none());
    let standing = popped.parent_route.as_ref().filter(|route| {
        held.is_some()
            || matches!(
                route.destination,
                crate::station_routes::ReturnRoute::Unrouted
            )
    });
    if let Some(terminal) = steps.iter().find(|step| {
        step.id == terminal_step_id
            && (standing.is_some()
                || unpublished.is_some()
                || step
                    .metadata
                    .get(crate::station_returns::HELD_FOR_RETURN)
                    .is_some())
    }) {
        let mut updated = terminal.clone();
        if let serde_json::Value::Object(map) = &mut updated.metadata {
            map.remove(crate::station_returns::HELD_FOR_RETURN);
        }
        let stands_at = standing
            .map(|route| &route.parent)
            .or(unpublished.map(|frame| &frame.admitted.station));
        if let Some(parent) = stands_at {
            if !updated.metadata.is_object() {
                updated.metadata = serde_json::json!({});
            }
            let mut wait = serde_json::json!({
                "station": parent,
                "child": admitted.station,
                "outcome": popped.outcome,
                "pop_event": pop.id,
                "since": stamp.timestamp.to_rfc3339(),
            });
            // The parent's own return ends the wait that names its frame.
            if let Some(frame) = unpublished {
                wait["frame"] = serde_json::json!(frame.id);
            }
            if let Some(route) = standing {
                wait["publication"] = serde_json::json!(route.publication);
                wait["version"] = route.version.into();
            }
            if let (
                Some((parent_frame, hold)),
                Some(crate::station_routes::ReturnRoute::ReturnToEnclosingStation { returns_as }),
            ) = (&held, standing.map(|route| &route.destination))
            {
                wait["returns_as"] = returns_as.clone().into();
                wait["frame"] = serde_json::json!(parent_frame);
                wait["missing"] = serde_json::json!(hold.missing);
                if let Some((id, title)) = &hold.terminal {
                    wait["terminal"] = title.clone().into();
                    wait["terminal_step"] = serde_json::json!(id);
                }
            }
            updated.metadata[crate::station_returns::HELD_FOR_PARENT_ROUTE] = wait;
        }
        write_terminal_metadata_in(tx, &updated, &stamp).await?;
    }
    Ok(FrameReturn::Returned(popped))
}

/// Apply a `return` route to the parent's own frame, after the child's pop
/// is recorded (design a46cd727 point 2). Completes the parent's terminal
/// and returns its frame when nothing else is asked for, in a SAVEPOINT;
/// otherwise answers the parent's frame and what it waits for, having
/// written nothing. The parent's own pop is the ordinary one, so the
/// station above routes its outcome there, one level per open frame.
async fn apply_return_route_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    popped: &crate::station_frames::FramePopped,
    stamp: &boss_core::publisher::EventStamp,
) -> Result<Option<(uuid::Uuid, crate::station_returns::RouteHold)>, JobsError> {
    use crate::station_returns::{RouteHold, RouteReturn, judge_return_route};

    let Some(route) = &popped.parent_route else {
        return Ok(None);
    };
    let crate::station_routes::ReturnRoute::ReturnToEnclosingStation { returns_as } =
        &route.destination
    else {
        return Ok(None);
    };
    // Read again: the child's return wrote packet outputs, steps and the
    // pop this parent is judged after.
    let job = job_locked(tx, &popped.job_id, "FOR UPDATE")
        .await?
        .ok_or(JobsError::NotFound(popped.job_id))?;
    let steps = all_steps_locked(tx, &popped.job_id, "FOR UPDATE").await?;
    let frames = validate_station_frame_history_in(tx, popped.job_id, &steps).await?;
    let parent = frames
        .iter()
        .rfind(|frame| frame.returned.is_none())
        .filter(|frame| frame.admitted.station == route.parent)
        .ok_or_else(|| {
            JobsError::Storage(format!(
                "station frame {} returned to `{}`, whose frame is not the top of the stack",
                popped.frame_id, route.parent
            ))
        })?;
    let admitted = &parent.admitted;
    let spec = crate::registry::workflow_version_in(
        &mut **tx,
        &admitted.workflow_kind,
        admitted.workflow_version,
    )
    .await
    .map_err(|error| JobsError::Storage(error.to_string()))?
    .ok_or_else(|| {
        JobsError::Storage(format!(
            "station frame {} is pinned to {}@v{}, which the registry does not hold",
            parent.id, admitted.workflow_kind, admitted.workflow_version
        ))
    })?;
    let (terminal, completed) = match judge_return_route(&job, parent, &spec, &steps, returns_as)
        .map_err(JobsError::Storage)?
    {
        RouteReturn::Through {
            terminal,
            completed,
        } => (terminal, completed),
        RouteReturn::Held(hold) => return Ok(Some((parent.id, hold))),
    };
    let step = steps
        .iter()
        .find(|step| step.id == terminal)
        .ok_or(JobsError::StepNotFound(terminal))?;
    let mut attempt = sqlx::Connection::begin(&mut **tx)
        .await
        .map_err(|error| JobsError::Storage(error.to_string()))?;
    if !completed {
        complete_routed_terminal_in(&mut attempt, &job, step, stamp).await?;
    }
    let returned = Box::pin(return_frame_in_tx(
        &mut attempt,
        &popped.job_id,
        terminal,
        stamp,
    ))
    .await;
    let missing = match returned {
        Ok(FrameReturn::Returned(_)) => {
            attempt
                .commit()
                .await
                .map_err(|error| JobsError::Storage(error.to_string()))?;
            return Ok(None);
        }
        Ok(FrameReturn::Held { fields, why, .. }) if fields.is_empty() => vec![why],
        Ok(FrameReturn::Held { fields, .. }) => fields
            .iter()
            .map(|field| format!("packet field `{field}`"))
            .collect(),
        // The parent's ordinary pop refused: the station above, or its
        // own outputs. Its terminal stays as it was, and the wait says why.
        Err(JobsError::SelectionConflict(why)) => vec![why],
        Ok(FrameReturn::NoTerminal) => {
            return Err(JobsError::Storage(format!(
                "step {terminal} is no terminal of station frame {}",
                parent.id
            )));
        }
        Err(other) => return Err(other),
    };
    attempt
        .rollback()
        .await
        .map_err(|error| JobsError::Storage(error.to_string()))?;
    let title = step.spec_slug.clone().unwrap_or_else(|| step.title.clone());
    Ok(Some((
        parent.id,
        RouteHold {
            terminal: Some((terminal, title)),
            missing,
        },
    )))
}

/// Complete a terminal a `return` route was judged free to complete, with
/// the markers every completer records (backlog 7a49a749).
async fn complete_routed_terminal_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    job: &Job,
    step: &Step,
    stamp: &boss_core::publisher::EventStamp,
) -> Result<(), JobsError> {
    use crate::events::{STEP_UPDATED, step_completion_markers, step_state_payload};

    let mut step = step.clone();
    step.status = StepStatus::Completed;
    step.completed_on = Some(stamp.timestamp.date_naive());
    step.completed_at = Some(stamp.timestamp);
    step.completed_by = Some(stamp.actor().clone());
    let written = sqlx::query(
        "UPDATE steps SET status = 'completed', completed_on = $2, completed_at = $3,
                completed_by = $4, updated_at = $3
          WHERE id = $1 AND status IN ('pending', 'ready')",
    )
    .bind(*step.id.inner().as_uuid())
    .bind(step.completed_on)
    .bind(stamp.timestamp)
    .bind(step.completed_by.as_ref().map(ToString::to_string))
    .execute(&mut **tx)
    .await
    .map_err(|error| JobsError::Storage(error.to_string()))?;
    if written.rows_affected() != 1 {
        return Err(JobsError::Storage(format!(
            "terminal {} moved under its row lock",
            step.id
        )));
    }
    let mut events = vec![stamp.event(STEP_UPDATED, step_state_payload(&step))];
    events.extend(step_completion_markers(stamp, Some(job), &step, None));
    for event in &events {
        crate::packet_budget::admit(event, true).map_err(JobsError::OverBudget)?;
        boss_events::outbox::record_event_in_tx(tx, event)
            .await
            .map_err(JobsError::Storage)?;
    }
    Ok(())
}

/// Read the audited frame prefix and remaining staged suffix in one
/// snapshot under the packet lock. The ordered relay can leave its
/// identical outbox copies behind after audit has accepted them. Answers
/// the replayed frames, in admission order, so a writer judges the stack
/// it validated.
async fn validate_station_frame_history_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    job: JobId,
    steps: &[Step],
) -> Result<Vec<crate::station_frames::StationFrame>, JobsError> {
    station_frame_history_in(tx, job, steps)
        .await
        .map(|(_, frames)| frames)
}

/// The validated frame events in audit order beside the frames they
/// replay to: which event came LAST is what says whether a packet still
/// stands where a pop left it (design a46cd727 point 4).
async fn station_frame_history_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    job: JobId,
    steps: &[Step],
) -> Result<
    (
        Vec<boss_core::event::Event>,
        Vec<crate::station_frames::StationFrame>,
    ),
    JobsError,
> {
    // At least one distinct step per push and at most one pop per push.
    // Read one extra row to detect a violated bound before replay.
    let max_events = steps.len().saturating_mul(2);
    let limit = i64::try_from(max_events.saturating_add(1))
        .map_err(|_| JobsError::Storage("station frame history bound exceeds bigint".into()))?;
    type Row = (
        uuid::Uuid,
        DateTime<Utc>,
        String,
        String,
        serde_json::Value,
        bool,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT event_id, timestamp, source, kind, payload, inconsistent
         FROM (
             SELECT 0 AS ledger, a.id, a.event_id, a.timestamp, a.source, a.kind, a.payload,
                    o.event_id IS NOT NULL AND (a.timestamp, a.source, a.kind, a.payload)
                    IS DISTINCT FROM (o.timestamp, o.source, o.kind, o.payload) AS inconsistent
             FROM audit_log a LEFT JOIN event_outbox o USING (event_id)
             WHERE a.payload->>'job_id' = $1
               AND a.kind IN ('jobs.job.station_frame_pushed', 'jobs.job.station_frame_popped')
             UNION ALL
             SELECT 1 AS ledger, o.id, o.event_id, o.timestamp, o.source, o.kind, o.payload,
                    a.event_id IS NOT NULL OR o.dead_lettered_at IS NOT NULL
                    OR o.delivered_at IS NOT NULL AS inconsistent
             FROM event_outbox o LEFT JOIN audit_log a USING (event_id)
             WHERE o.payload->>'job_id' = $1
               AND o.kind IN ('jobs.job.station_frame_pushed', 'jobs.job.station_frame_popped')
               AND (a.event_id IS NULL OR a.payload->>'job_id' IS DISTINCT FROM $1
                    OR a.kind NOT IN ('jobs.job.station_frame_pushed', 'jobs.job.station_frame_popped'))
         ) AS frames
         ORDER BY ledger, id LIMIT $2",
    )
    .bind(job.to_string())
    .bind(limit)
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| JobsError::Storage(error.to_string()))?;
    if rows.len() > max_events {
        return Err(JobsError::Storage(format!(
            "station frame history exceeds the step bound for packet {job}"
        )));
    }
    let mut events = Vec::with_capacity(rows.len());
    for (id, timestamp, source, kind, payload, inconsistent) in rows {
        if inconsistent {
            return Err(JobsError::Storage(format!(
                "station frame event {id} has conflicting or undeliverable evidence"
            )));
        }
        events.push(boss_core::event::Event {
            id,
            timestamp,
            source,
            kind,
            payload,
        });
    }
    let frames = crate::station_frames::replay(job, &events)
        .map_err(|error| JobsError::Storage(format!("station frame history for {job}: {error}")))?;
    let step_ids: std::collections::HashSet<_> = steps.iter().map(|step| step.id).collect();
    for id in frames.iter().flat_map(|frame| &frame.admitted.step_ids) {
        if !step_ids.contains(id) {
            return Err(JobsError::Storage(format!(
                "station frame history for {job} names missing step {id}"
            )));
        }
    }
    Ok((events, frames))
}

/// Judge the repair watch's alarm, car and original review inside the retirement writer's
/// transaction. `None` leaves an ineligible or unreadable alarm open.
/// Eligibility supplies evidence only. The writer must still validate its
/// authority and the alarm's permitted transition in the same transaction.
pub async fn lock_stale_changes_alarm_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    alarm_id: &JobId,
    car_id: &JobId,
    review_id: &JobId,
) -> Result<Option<crate::changes_alarm_retirement::StaleReason>, JobsError> {
    let mut ids = [alarm_id, car_id, review_id];
    ids.sort_unstable_by_key(|id| *id.inner().as_uuid());
    if ids.windows(2).any(|pair| pair[0] == pair[1]) {
        return Ok(None);
    }

    // Reserve write modes in the order native selection fences them. Job
    // locks protect the verdict and alarm identity and fence insertion of
    // additional car steps through the job foreign key.
    sqlx::query("LOCK TABLE jobs IN ROW EXCLUSIVE MODE")
        .execute(&mut **tx)
        .await
        .map_err(|error| JobsError::Storage(error.to_string()))?;
    let mut jobs = std::collections::HashMap::with_capacity(ids.len());
    for id in ids {
        let Some(job) = job_locked(tx, id, "FOR UPDATE").await? else {
            return Ok(None);
        };
        jobs.insert(*id, job);
    }
    let (Some(alarm), Some(car), Some(review)) = (
        jobs.remove(alarm_id),
        jobs.remove(car_id),
        jobs.remove(review_id),
    ) else {
        return Ok(None);
    };
    // The create door stamps the filer once. The human owner receives the
    // alarm, and the remaining alarm metadata alone does not identify its
    // raiser. Read that admission stamp while still holding the alarm row.
    if alarm.kind != "backlog-item"
        || alarm.metadata[crate::opened_by::OPENED_BY_KEY].as_str()
            != Some(crate::changes_alarm_retirement::FILER)
        || car.kind != "ship-a-change"
        || review.kind != "agent-run"
        || alarm.partition != car.partition
        || alarm.partition != review.partition
    {
        return Ok(None);
    }

    reserve_step_write(tx).await?;
    let slugs = ["review", "release", "merged", "abandoned"].map(str::to_string);
    let steps = steps_locked(tx, car_id, &slugs, "FOR SHARE").await?;
    for slug in &slugs {
        if steps
            .iter()
            .filter(|step| step.spec_slug.as_deref() == Some(slug.as_str()))
            .count()
            > 1
        {
            return Ok(None);
        }
    }
    let row =
        |job| serde_json::to_value(job).map_err(|error| JobsError::Storage(error.to_string()));
    let mut car_row = row(car)?;
    car_row["steps"] =
        serde_json::to_value(steps).map_err(|error| JobsError::Storage(error.to_string()))?;
    Ok(crate::changes_alarm_retirement::classify_stale_alarm(
        &row(alarm)?,
        &row(review)?,
        &car_row,
    ))
}

/// Guarded admission's whole decision inside one transaction (backlog
/// 84a010cb, car 3; the port doc on
/// [`JobsRepository::guarded_admission_at`] states the contract). The
/// caller commits on `Admitted` or `Suppressed` and rolls back on every
/// other answer and on an error.
///
/// LOCK ORDER — job rows, then the step-write reservation, then step
/// rows — the order every writer these locks fence takes: the close and
/// cancel doors lock the job row `FOR UPDATE` first, and the step write
/// door reserves the table and then locks its one row. So this cannot
/// deadlock against them; it either waits for a writer that came first
/// and then SEES its commit (a locking read in READ COMMITTED returns
/// the newest row version), or makes that writer wait for this commit.
async fn guarded_admission_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    request: &crate::guarded_admission::Request,
    due_events: &(dyn for<'s> Fn(&'s Step) -> Vec<boss_core::event::Event> + Send + Sync),
) -> Result<crate::guarded_admission::Outcome, JobsError> {
    use crate::guarded_admission::{self as ga, Decision, Outcome};
    // Job rows. The intent FOR UPDATE: one attempt per intent at a time.
    // The source FOR SHARE: the close door's FOR UPDATE waits for this
    // commit, and attempts of other intents on the same source do not.
    // The child FOR SHARE, when one already stands under the envelope's
    // id. The source and child ids are read leniently off the locked
    // envelope here; `preflight` below refuses one that is malformed.
    let intent = job_locked(tx, &request.intent, "FOR UPDATE").await?;
    let envelope = intent.as_ref().map(|j| &j.metadata);
    let source_id = envelope.and_then(ga::Binding::source_of);
    let child_id = envelope.and_then(ga::Binding::child_of);
    let source = match &source_id {
        Some(id) => job_locked(tx, id, "FOR SHARE").await?,
        None => None,
    };
    let existing = match &child_id {
        Some(id) => job_locked(tx, id, "FOR SHARE").await?,
        None => None,
    };
    // Step rows, after the reservation every step write takes first
    // (review ef1836b7, B1): the intent's `due` step FOR UPDATE, then
    // the source's named guard steps FOR SHARE — the step write door's
    // FOR UPDATE on an answer waits for this commit.
    reserve_step_write(tx).await?;
    let due_steps = steps_locked(
        tx,
        &request.intent,
        &[ga::DUE_STEP.to_string()],
        "FOR UPDATE",
    )
    .await?;
    let (binding, due) = match ga::preflight(intent.as_ref(), &due_steps, request) {
        Ok(bound) => bound,
        Err(outcome) => return Ok(*outcome),
    };
    let named: Vec<String> = binding.guard.steps.iter().map(|g| g.step.clone()).collect();
    let source_steps = steps_locked(tx, &binding.guard.source_job, &named, "FOR SHARE").await?;
    // An existing child's WHOLE step graph, FOR SHARE, after the source's
    // steps (still step rows, still after the reservation): it is
    // reconciled only when its graph is the requested one (review
    // b12f08eb, P1), and a step writer on it waits for this commit.
    let existing_steps = match &existing {
        Some(_) => all_steps_locked(tx, &binding.child_id, "FOR SHARE").await?,
        None => Vec::new(),
    };
    let judged = ga::judge(&binding.guard, source.as_ref(), &source_steps);
    let standing = existing.as_ref().map(|job| ga::Existing {
        job,
        steps: &existing_steps,
    });
    let (outcome, due) = match ga::decide(judged, &due, &binding, standing, request) {
        Decision::Answer(outcome) => return Ok(outcome),
        Decision::Suppress { reason, due } => (
            Outcome::Suppressed {
                reason,
                due: due.clone(),
            },
            due,
        ),
        Decision::Admit { reconciled, due } => {
            if !reconciled {
                let admission = admit_graph_in_tx(
                    tx,
                    &request.child,
                    &request.child_steps,
                    request.now,
                    &request.child_job_events,
                    &request.child_step_events,
                )
                .await?;
                // The child row was read under a lock above and was
                // absent; only a writer outside this contract could
                // have inserted it since, and the attempt is retried.
                if admission != Admission::Admitted {
                    return Err(JobsError::Storage(format!(
                        "child {} appeared during its guarded admission",
                        binding.child_id
                    )));
                }
            }
            (
                Outcome::Admitted {
                    child: binding.child_id,
                    reconciled,
                    due: due.clone(),
                },
                due,
            )
        }
    };
    // The intent's decision: the `due` step's terminal write, guarded on
    // the row still being undecided (it is locked FOR UPDATE above).
    let written = sqlx::query(
        "UPDATE steps SET status = 'completed', metadata = $2, completed_on = $3, \
                completed_at = $4, completed_by = $5, updated_at = $6 \
          WHERE id = $1 AND status NOT IN ('completed', 'skipped')",
    )
    .bind(*due.id.inner().as_uuid())
    .bind(&due.metadata)
    .bind(due.completed_on)
    .bind(due.completed_at)
    .bind(due.completed_by.as_ref().map(ToString::to_string))
    .bind(request.now)
    .execute(&mut **tx)
    .await
    .map_err(|error| JobsError::Storage(error.to_string()))?;
    if written.rows_affected() != 1 {
        return Err(JobsError::Storage(format!(
            "the `{}` step {} was not written",
            ga::DUE_STEP,
            due.id
        )));
    }
    for event in due_events(&due) {
        boss_events::outbox::record_event_in_tx(tx, &event)
            .await
            .map_err(JobsError::Storage)?;
    }
    Ok(outcome)
}

/// Every packet pinned to one Workflow row, in any status — the one
/// statement behind `jobs_pinned_to_workflow` AND the Pg registry's
/// discard, which runs it inside its own transaction (backlog
/// ce8b7d66), so the two cannot count differently. Served by the
/// `jobs_kind_version` index; the lowest id is the one named, as the
/// in-memory adapter picks.
pub(crate) async fn pinned_to_workflow<'e, E: sqlx::PgExecutor<'e>>(
    exec: E,
    kind: &str,
    version: i32,
) -> Result<crate::port::PinnedJobs, sqlx::Error> {
    let (count, first): (i64, Option<uuid::Uuid>) = sqlx::query_as(
        "SELECT COUNT(*), MIN(id::text)::uuid FROM jobs \
         WHERE kind = $1 AND workflow_version = $2",
    )
    .bind(kind)
    .bind(version)
    .fetch_one(exec)
    .await?;
    Ok(crate::port::PinnedJobs {
        count,
        first: first.map(JobId::from_uuid),
    })
}

/// The log's own flow row mapped into the station-facing cell, at the
/// adapter boundary.
fn flow_cells(
    rows: Vec<boss_events::tail_http::StepFlowRow>,
) -> Vec<crate::station_flow::FlowCell> {
    rows.into_iter()
        .map(|r| crate::station_flow::FlowCell {
            job_kind: r.job_kind,
            step_kind: r.step_kind,
            spec_slug: r.spec_slug,
            authority_role: r.authority_role,
            arrived: r.arrived,
            served: r.served,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Trait implementation
// ---------------------------------------------------------------------------

#[async_trait]
impl JobsRepository for PgJobs {
    async fn admit_station_frame_at(
        &self,
        job_id: &JobId,
        station_id: &str,
        push_id: uuid::Uuid,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<Option<crate::station_frames::FramePushed>, JobsError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
        let frame = admit_station_frame_in_tx(&mut tx, job_id, station_id, push_id, stamp).await?;
        tx.commit()
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
        Ok(frame)
    }

    async fn hand_off_to_station_at(
        &self,
        job_id: &JobId,
        step_id: StepId,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::station_frames::HandOff, JobsError> {
        use crate::events::{STEP_UPDATED, step_state_payload};
        use crate::station_frames::{
            AT_STATION, DEFAULT_ADMISSION_WORKFLOW, HandOff, hand_off_push_id,
        };

        let push_id = hand_off_push_id(step_id);
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
        let job = job_locked(&mut tx, job_id, "FOR UPDATE")
            .await?
            .ok_or(JobsError::NotFound(*job_id))?;
        let steps = all_steps_locked(&mut tx, job_id, "FOR UPDATE").await?;
        let mut step = steps
            .iter()
            .find(|step| step.id == step_id)
            .cloned()
            .ok_or(JobsError::StepNotFound(step_id))?;
        if step.kind != AT_STATION {
            return Err(JobsError::SelectionConflict(format!(
                "step {step_id} is a `{}` step; only an `{AT_STATION}` step hands its packet to a station",
                step.kind
            )));
        }
        // A retry of a hand-off that landed reads its frame back, before
        // the station returns and after: the return completes this step
        // and the replayed history still holds the returned frame, so a
        // retry after a fast return is the same admission, not a 409
        // (backlog 7546237f).
        if matches!(step.status, StepStatus::Active | StepStatus::Completed)
            && step.metadata.get("frame_id") == Some(&serde_json::json!(push_id.to_string()))
        {
            let frames = validate_station_frame_history_in(&mut tx, *job_id, &steps).await?;
            let frame = frames
                .into_iter()
                .find(|frame| frame.id == push_id)
                .ok_or_else(|| {
                    JobsError::Storage(format!(
                        "step {step_id} records frame {push_id}, which the packet's history does not hold"
                    ))
                })?;
            return Ok(HandOff::Admitted(frame.admitted));
        }
        if step.status != StepStatus::Ready {
            return Err(JobsError::SelectionConflict(format!(
                "step {step_id} is {:?}; a hand-off admits only from ready",
                step.status
            )));
        }
        let station_id = step
            .metadata
            .get("station")
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .map(str::to_owned);
        let mut admits_with_nothing = false;
        let refusal = match station_id.as_deref() {
            None => Some(format!(
                "step {step_id} names no station (metadata.station)"
            )),
            Some(station_id) => {
                match crate::stations::lock_active_by_id(&mut tx, station_id).await {
                    Err(crate::stations::StationError::Storage(message)) => {
                        return Err(JobsError::Storage(message));
                    }
                    Err(other) => Some(format!("station {station_id}: {other}")),
                    Ok(row) => {
                        admits_with_nothing = row.admission_kind().is_none();
                        row.trust_boundary.map(|mark| {
                            format!(
                                "station {station_id} declares trust boundary {mark:?}; a route \
                                 across a trust boundary is held for David until routing rules \
                                 carry that hold (aae79d4d)"
                            )
                        })
                    }
                }
            }
        };
        let refusal = match (refusal, station_id.as_deref()) {
            (Some(why), _) => why,
            (None, Some(station_id)) => {
                match admit_station_frame_in_tx(&mut tx, job_id, station_id, push_id, stamp).await {
                    Ok(Some(frame)) => {
                        let stamp = stamp.clone().with_partition(job.partition);
                        step.status = StepStatus::Active;
                        if let serde_json::Value::Object(map) = &mut step.metadata {
                            map.insert("frame_id".into(), push_id.to_string().into());
                            map.insert("admitted_at".into(), stamp.timestamp.to_rfc3339().into());
                            map.remove("admission_refused");
                        }
                        sqlx::query(
                            "UPDATE steps SET status = 'active', metadata = $2, updated_at = $3
                              WHERE id = $1 AND status = 'ready'",
                        )
                        .bind(*step_id.inner().as_uuid())
                        .bind(&step.metadata)
                        .bind(stamp.timestamp)
                        .execute(&mut *tx)
                        .await
                        .map_err(|error| JobsError::Storage(error.to_string()))?;
                        let event = stamp.event(STEP_UPDATED, step_state_payload(&step));
                        crate::packet_budget::admit(&event, true).map_err(JobsError::OverBudget)?;
                        boss_events::outbox::record_event_in_tx(&mut tx, &event)
                            .await
                            .map_err(JobsError::Storage)?;
                        tx.commit()
                            .await
                            .map_err(|error| JobsError::Storage(error.to_string()))?;
                        return Ok(HandOff::Admitted(frame));
                    }
                    Ok(None) if admits_with_nothing => format!(
                        "station {station_id} declares no admits_with and is not a standing station, so it takes no {DEFAULT_ADMISSION_WORKFLOW} frame"
                    ),
                    Ok(None) => format!(
                        "station {station_id} declares no admits_with and no {DEFAULT_ADMISSION_WORKFLOW} workflow is active"
                    ),
                    Err(JobsError::SelectionConflict(why)) => {
                        format!("station {station_id}: {why}")
                    }
                    Err(other) => return Err(other),
                }
            }
            (None, None) => unreachable!("a missing station is a refusal"),
        };

        // A REFUSAL IS RECORDED, NEVER SWALLOWED. Whatever the admission
        // staged rolls back; the reason goes on the step, which stays
        // ready, so the stall shows where the packet waits. The same
        // reason is not written twice, so a retrying caller adds nothing.
        tx.rollback()
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
        let job = job_locked(&mut tx, job_id, "FOR UPDATE")
            .await?
            .ok_or(JobsError::NotFound(*job_id))?;
        let mut step = all_steps_locked(&mut tx, job_id, "FOR UPDATE")
            .await?
            .into_iter()
            .find(|step| step.id == step_id)
            .ok_or(JobsError::StepNotFound(step_id))?;
        let recorded = step
            .metadata
            .pointer("/admission_refused/why")
            .and_then(serde_json::Value::as_str);
        if step.status == StepStatus::Ready && recorded != Some(refusal.as_str()) {
            let stamp = stamp.clone().with_partition(job.partition);
            if let serde_json::Value::Object(map) = &mut step.metadata {
                map.insert(
                    "admission_refused".into(),
                    serde_json::json!({"why": refusal, "at": stamp.timestamp.to_rfc3339()}),
                );
            } else {
                step.metadata = serde_json::json!({
                    "admission_refused": {"why": refusal, "at": stamp.timestamp.to_rfc3339()}
                });
            }
            sqlx::query("UPDATE steps SET metadata = $2, updated_at = $3 WHERE id = $1")
                .bind(*step_id.inner().as_uuid())
                .bind(&step.metadata)
                .bind(stamp.timestamp)
                .execute(&mut *tx)
                .await
                .map_err(|error| JobsError::Storage(error.to_string()))?;
            let event = stamp.event(STEP_UPDATED, step_state_payload(&step));
            crate::packet_budget::admit(&event, true).map_err(JobsError::OverBudget)?;
            boss_events::outbox::record_event_in_tx(&mut tx, &event)
                .await
                .map_err(JobsError::Storage)?;
        }
        tx.commit()
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
        Ok(HandOff::Refused(refusal))
    }

    async fn return_station_frame_at(
        &self,
        job_id: &JobId,
        terminal_step_id: StepId,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<Option<crate::station_frames::FramePopped>, JobsError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
        let answer = match return_frame_in_tx(&mut tx, job_id, terminal_step_id, stamp).await? {
            FrameReturn::NoTerminal => return Ok(None),
            FrameReturn::Returned(popped) => Ok(Some(popped)),
            // THE PACKET STANDS AT THE STATION WITH A NAMED WAIT (dbcc0fed
            // clause 4, design ac03ddee D4): the frame stays, nothing is
            // skipped, popped or output, and the completed terminal names
            // the outcome and every missing field, or why the packet would
            // be in two places (5ecfe669), the frame and its station —
            // committed, so the served read says why the packet has not
            // moved. A re-send refused for the same wait writes nothing new.
            FrameReturn::Held {
                frame,
                station,
                terminal,
                outcome,
                fields,
                why,
            } => {
                let key = crate::station_returns::HELD_FOR_RETURN;
                let mut record = crate::station_returns::held_for_return(
                    frame,
                    &station,
                    &outcome,
                    &fields,
                    terminal.metadata.get(key),
                    &stamp.timestamp.to_rfc3339(),
                );
                if fields.is_empty() {
                    record["why"] = why.clone().into();
                }
                if terminal.metadata.get(key) != Some(&record) {
                    let job = job_locked(&mut tx, job_id, "FOR UPDATE")
                        .await?
                        .ok_or(JobsError::NotFound(*job_id))?;
                    let stamp = stamp.clone().with_partition(job.partition);
                    let mut held = *terminal;
                    if !held.metadata.is_object() {
                        held.metadata = serde_json::Value::Object(Default::default());
                    }
                    held.metadata[key] = record;
                    write_terminal_metadata_in(&mut tx, &held, &stamp).await?;
                }
                Err(JobsError::SelectionConflict(format!(
                    "station frame {frame} was not returned: {why}"
                )))
            }
        };
        tx.commit()
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
        answer
    }

    async fn station_frames(
        &self,
        job_id: &JobId,
    ) -> Result<Vec<crate::station_frames::StationFrame>, JobsError> {
        // One snapshot, read-only and unlocked: the steps bound the frame
        // history and must hold every step it names, and an admission
        // commits its steps with its push, so both reads see it or neither.
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
        let steps = all_steps_locked(&mut tx, job_id, "").await?;
        let frames = validate_station_frame_history_in(&mut tx, *job_id, &steps).await?;
        tx.commit()
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
        Ok(frames)
    }

    async fn standing_without_route(
        &self,
        parent: &str,
    ) -> Result<crate::station_frames::StandingAtParent, JobsError> {
        use crate::station_frames::{
            AT_STATION, HAND_OFF_FRAME_ID, STANDING_READ_BOUND, StandingAtParent, UnreadPacket,
        };

        // One read-only snapshot over both ledgers, since a pop committed
        // just now may not have reached audit yet. The query selects the
        // open packets whose LATEST frame event is a return, into an
        // innermost open frame of `parent`, that no route took on and no
        // hand-off with a step open after it (89723c2c); a packet still
        // at work there is never a candidate, so
        // it cannot crowd out one that stands (e8ff389d). Longest wait
        // first. Each is then judged from its own whole frame history.
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
        let bound = i64::try_from(STANDING_READ_BOUND)
            .map_err(|_| JobsError::Storage("standing read bound exceeds bigint".into()))?;
        let candidates: Vec<(uuid::Uuid, i64)> = sqlx::query_as(
            "WITH moves AS MATERIALIZED (
                 SELECT 0 AS ledger, id, event_id, timestamp, kind, payload,
                        payload->>'job_id' AS job_id
                   FROM audit_log
                  WHERE kind IN ('jobs.job.station_frame_pushed', 'jobs.job.station_frame_popped')
                 UNION ALL
                 SELECT 1, o.id, o.event_id, o.timestamp, o.kind, o.payload,
                        o.payload->>'job_id'
                   FROM event_outbox o
                  WHERE o.kind IN ('jobs.job.station_frame_pushed', 'jobs.job.station_frame_popped')
                    AND NOT EXISTS (SELECT 1 FROM audit_log a WHERE a.event_id = o.event_id)
             ), innermost AS (
                 SELECT DISTINCT ON (push.job_id) push.job_id, push.payload->>'station' AS station,
                        push.payload->'step_ids' AS step_ids
                   FROM moves push
                  WHERE push.kind = 'jobs.job.station_frame_pushed'
                    AND NOT EXISTS (
                        SELECT 1 FROM moves pop
                         WHERE pop.kind = 'jobs.job.station_frame_popped'
                           AND pop.payload->>'frame_id' = push.event_id::text)
                  ORDER BY push.job_id, push.ledger DESC, push.id DESC
             ), latest AS (
                 SELECT DISTINCT ON (job_id) job_id, kind, payload, timestamp
                   FROM moves ORDER BY job_id, ledger DESC, id DESC
             )
             SELECT j.id, count(*) OVER ()
               FROM latest
               JOIN innermost ON innermost.job_id = latest.job_id AND innermost.station = $1
               JOIN jobs j ON j.id::text = latest.job_id AND j.status = 'open'
              WHERE latest.kind = 'jobs.job.station_frame_popped'
                AND COALESCE(latest.payload #>> '{parent_route,destination,kind}', 'unrouted')
                    = 'unrouted'
                AND NOT EXISTS (
                    SELECT 1 FROM steps s
                     WHERE s.job_id = j.id AND s.kind = $3 AND s.status = 'completed'
                       AND s.metadata->>$4 = latest.payload->>'frame_id'
                       AND EXISTS (
                           SELECT 1 FROM steps o
                            WHERE o.job_id = j.id AND o.status IN ('ready', 'active')
                              AND (innermost.step_ids ? o.id::text)
                                = (innermost.step_ids ? s.id::text)))
              ORDER BY latest.timestamp, j.id LIMIT $2",
        )
        .bind(parent)
        .bind(bound)
        .bind(AT_STATION)
        .bind(HAND_OFF_FRAME_ID)
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| JobsError::Storage(error.to_string()))?;
        let total = candidates
            .first()
            .map_or(Ok(0), |(_, total)| usize::try_from(*total))
            .map_err(|_| JobsError::Storage("standing packet count is negative".into()))?;
        let mut packets = Vec::new();
        let mut unread = Vec::new();
        for (id, _) in &candidates {
            let job = JobId::from_uuid(*id);
            let read = async {
                let steps = all_steps_locked(&mut tx, &job, "").await?;
                let (events, frames) = station_frame_history_in(&mut tx, job, &steps).await?;
                Ok::<_, JobsError>(crate::station_frames::standing_without_route(
                    &events, &frames, &steps, parent,
                ))
            }
            .await;
            match read {
                Ok(standing) => packets.extend(standing),
                // ONE DAMAGED PACKET HIDES NO OTHER: it is named with why.
                // A database that stopped answering is not a damaged
                // packet, and the next statement in the snapshot says
                // which of the two this was.
                Err(why) => {
                    sqlx::query("SELECT 1")
                        .execute(&mut *tx)
                        .await
                        .map_err(|_| JobsError::Storage(why.to_string()))?;
                    unread.push(UnreadPacket {
                        job_id: job,
                        why: why.to_string(),
                    });
                }
            }
        }
        tx.commit()
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
        Ok(StandingAtParent {
            read_whole: unread.is_empty() && candidates.len() == total,
            packets,
            total,
            unread,
        })
    }

    async fn operating_rule_lineage(
        &self,
        name: &str,
        before: Option<i32>,
    ) -> Result<crate::rule_lineage::OperatingRuleLineage, JobsError> {
        use crate::rule_lineage::{OperatingRule, OperatingRuleLineage, OperatingRuleVersion};
        use sqlx::types::Json;

        const PAGE_SIZE: usize = 50;
        // The two reads share one statement snapshot, so a publication
        // cannot make the active value disagree with the lineage page.
        let (active, Json(mut versions)) =
            sqlx::query_as::<_, (Option<Json<OperatingRule>>, Json<Vec<OperatingRuleVersion>>)>(
                "SELECT
                (SELECT to_jsonb(rule)
                   FROM (SELECT name, version, reader, kind, owner_station, value, why
                           FROM operating_rules WHERE name = $1 AND status = 'active') AS rule),
                COALESCE(
                    (SELECT jsonb_agg(to_jsonb(page) ORDER BY page.version DESC)
                       FROM (SELECT version, status
                               FROM operating_rules
                              WHERE name = $1 AND ($2::int IS NULL OR version < $2)
                              ORDER BY version DESC LIMIT $3) AS page),
                    '[]'::jsonb
                )",
            )
            .bind(name)
            .bind(before)
            .bind((PAGE_SIZE + 1) as i64)
            .fetch_one(&self.pool)
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
        let next_before = if versions.len() > PAGE_SIZE {
            versions.truncate(PAGE_SIZE);
            versions.last().map(|row| row.version)
        } else {
            None
        };
        Ok(OperatingRuleLineage {
            active: active.map(|Json(rule)| rule),
            versions,
            next_before,
        })
    }

    async fn resource_occupancy(
        &self,
        station: Option<&str>,
    ) -> Result<crate::resource_occupancy::Reading, JobsError> {
        crate::flow_resources_pg::occupancy(&self.pool, station, self.lease_budget).await
    }
    async fn observe_dispatch_demands(
        &self,
        bill: &crate::resources::ResourceBill,
        metadata: &serde_json::Value,
        holder: &str,
        station: Option<&str>,
    ) -> Result<Vec<crate::flow_resources::Demand>, JobsError> {
        crate::flow_resources_pg::observe_dispatch_demands(
            &self.pool,
            bill,
            metadata,
            holder,
            station,
            self.lease_budget,
        )
        .await
    }

    async fn resource_pool_version(
        &self,
        name: &str,
        version: i32,
    ) -> Result<Option<crate::pools::PoolSpec>, JobsError> {
        let row:Option<sqlx::types::Json<Box<serde_json::value::RawValue>>>=sqlx::query_scalar(
            "SELECT spec || jsonb_build_object('status',status) FROM resource_pools WHERE name=$1 AND version=$2")
            .bind(name).bind(version).fetch_optional(&self.pool).await.map_err(|e|JobsError::Storage(e.to_string()))?;
        row.map(|r| crate::resource_history::pool(r.0.get()).map_err(JobsError::Storage))
            .transpose()
    }
    async fn active_resource_pools(&self) -> Result<Vec<crate::pools::PoolSpec>, JobsError> {
        crate::pools::PoolRegistry::list_active(&crate::pools::PgPools::new(self.pool.clone()))
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))
    }
    async fn resource_pool_is_active(&self, name: &str) -> Result<bool, JobsError> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM resource_pools WHERE name = $1 AND status = 'active')",
        )
        .bind(name)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))
    }
    async fn bind_resource_identity_at(
        &self,
        step: &StepId,
        actor: &str,
        binding: &crate::resource_leases::IdentityBinding,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<(), JobsError> {
        crate::resource_leases_pg::bind_identity(
            &self.pool,
            step,
            actor,
            binding,
            stamp,
            self.lease_budget,
        )
        .await
    }
    async fn sweep_resource_leases_at(
        &self,
        stamp: &boss_core::publisher::EventStamp,
        limit: usize,
    ) -> Result<crate::resource_leases::SweepResult, JobsError> {
        crate::resource_leases_pg::sweep(&self.pool, stamp, limit, self.lease_budget).await
    }
    async fn stock_obligations(
        &self,
        acquisition: uuid::Uuid,
    ) -> Result<Vec<crate::resource_leases::StockObligation>, JobsError> {
        crate::resource_leases_pg::obligations(&self.pool, acquisition).await
    }
    async fn resource_waiting_rows(
        &self,
        pool: &str,
    ) -> Result<Vec<crate::flow_resources::WaitingRow>, JobsError> {
        let rows: Vec<(uuid::Uuid, uuid::Uuid, Option<String>, serde_json::Value)> =
            sqlx::query_as(
                "SELECT s.job_id, s.id, s.assignee_id, s.metadata->'waiting_on' \
                 FROM steps s JOIN jobs j ON j.id = s.job_id \
                 WHERE s.status = 'ready' AND j.status NOT IN ('closed', 'cancelled') \
                   AND s.metadata->'waiting_on'->>'resource' = $1",
            )
            .bind(pool)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok(rows
            .into_iter()
            .map(|(job, step, assignee, wait)| {
                (
                    JobId::from_uuid(job),
                    StepId::from_uuid(step),
                    assignee,
                    wait,
                )
            })
            .collect())
    }
    async fn discharge_stock_at(
        &self,
        acquisition: uuid::Uuid,
        pool: &str,
        actor: &str,
        evidence: uuid::Uuid,
        verifier: &dyn crate::resource_leases::ResourceReturnVerifier,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<(), JobsError> {
        crate::resource_leases_pg::discharge(
            &self.pool,
            acquisition,
            pool,
            actor,
            evidence,
            verifier,
            stamp,
            self.lease_budget,
        )
        .await
    }
    async fn create_job_with_steps_at(
        &self,
        job: &Job,
        steps: &[Step],
        now: chrono::DateTime<chrono::Utc>,
        job_events: &[boss_core::event::Event],
        step_events: &[boss_core::event::Event],
    ) -> Result<Admission, JobsError> {
        refuse_before_admission(job, steps, step_events)?;
        let mut tx = self
            .pool
            .begin_with(LINK_WRITER_BEGIN)
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        // The statement list is `admit_graph_in_tx`'s, shared with
        // guarded admission (backlog 84a010cb, car 3). An error drops
        // `tx`, and sqlx rolls it back.
        let admission =
            admit_graph_in_tx(&mut tx, job, steps, now, job_events, step_events).await?;
        match admission {
            Admission::Admitted => tx.commit().await,
            // The birth-subject row is the winner's to have written.
            Admission::AlreadyAdmitted => tx.rollback().await,
        }
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok(admission)
    }

    async fn create_job_if_no_open_subject_at(
        &self,
        job: &Job,
        steps: &[Step],
        now: chrono::DateTime<chrono::Utc>,
        job_events: &[boss_core::event::Event],
        step_events: &[boss_core::event::Event],
    ) -> Result<Option<Admission>, JobsError> {
        crate::port::require_open_admission(job)?;
        refuse_before_admission(job, steps, step_events)?;
        let storage = |error: sqlx::Error| JobsError::Storage(error.to_string());
        let mut tx = self.pool.begin().await.map_err(storage)?;
        // Read on a fresh snapshot after the preceding writer commits.
        // The separate lock statement also serializes an empty lane.
        sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtext('jobs.open_subject:' || $1), hashtext($2))",
        )
        .bind(&job.kind)
        .bind(&job.subject.id)
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
        let occupied: bool = sqlx::query_scalar(
            "SELECT NOT EXISTS (SELECT 1 FROM jobs WHERE id = $1) AND EXISTS (
                SELECT 1 FROM jobs WHERE kind = $2 AND subject_id = $3 AND status = 'open'
            )",
        )
        .bind(*job.id.inner().as_uuid())
        .bind(&job.kind)
        .bind(&job.subject.id)
        .fetch_one(&mut *tx)
        .await
        .map_err(storage)?;
        if occupied {
            tx.rollback().await.map_err(storage)?;
            return Ok(None);
        }
        let admission =
            admit_graph_in_tx(&mut tx, job, steps, now, job_events, step_events).await?;
        match admission {
            Admission::Admitted => tx.commit().await,
            Admission::AlreadyAdmitted => tx.rollback().await,
        }
        .map_err(storage)?;
        Ok(Some(admission))
    }

    async fn guarded_admission_at(
        &self,
        request: &crate::guarded_admission::Request,
        due_events: &(dyn for<'s> Fn(&'s Step) -> Vec<boss_core::event::Event> + Send + Sync),
    ) -> Result<crate::guarded_admission::Outcome, JobsError> {
        use crate::guarded_admission::Outcome;
        refuse_before_admission(
            &request.child,
            &request.child_steps,
            &request.child_step_events,
        )?;
        let mut tx = self
            .pool
            .begin_with(LINK_WRITER_BEGIN)
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        let outcome = guarded_admission_in_tx(&mut tx, request, due_events).await?;
        match outcome {
            Outcome::Admitted { .. } | Outcome::Suppressed { .. } => tx.commit().await,
            _ => tx.rollback().await,
        }
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok(outcome)
    }

    /// No live caller is enabled by this adapter implementation (f375ae85).
    /// Protocol admissibility and authority remain the future door's work.
    async fn translate_packet_at(
        &self,
        request: &crate::packet_translation::Request,
        stamp: &boss_core::publisher::EventStamp,
        prepare_until: tokio::time::Instant,
        markers: &(dyn for<'j> Fn(&'j Job) -> Vec<boss_core::event::Event> + Send + Sync),
    ) -> Result<crate::packet_translation::Outcome, crate::packet_translation::Error> {
        self.translate_packet_impl(request, None, stamp, prepare_until, markers)
            .await
            .map(|answer| answer.outcome)
    }

    async fn translate_packet_command_at(
        &self,
        command: &crate::packet_translation::command::Command,
        stamp: &boss_core::publisher::EventStamp,
        prepare_until: tokio::time::Instant,
        markers: &(dyn for<'j> Fn(&'j Job) -> Vec<boss_core::event::Event> + Send + Sync),
    ) -> Result<crate::packet_translation::command::CommandOutcome, crate::packet_translation::Error>
    {
        self.translate_packet_impl(
            &command.request,
            Some(command),
            stamp,
            prepare_until,
            markers,
        )
        .await?
        .into_command()
    }

    async fn packet_translation_receipt(
        &self,
        source: &JobId,
        actor: &str,
        command_id: uuid::Uuid,
    ) -> Result<Option<crate::packet_translation::command::Receipt>, JobsError> {
        translation_receipt_on(&self.pool, source, actor, command_id).await
    }

    async fn get_job(&self, id: &JobId) -> Result<Option<Job>, JobsError> {
        get_job_on(&self.pool, id).await
    }

    /// One query for the set, not one per packet: the scope cut of a
    /// 50,000-row `all_assigned` read judges every row's packet
    /// (backlog 046832d3, review finding #6). Same columns as
    /// [`Self::get_job`], so a packet reads the same either way.
    async fn get_jobs(&self, ids: &[JobId]) -> Result<Vec<Job>, JobsError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let uuids: Vec<uuid::Uuid> = ids.iter().map(|id| *id.inner().as_uuid()).collect();
        jobs_by_id_on(&self.pool, &uuids).await
    }

    /// One ordered `LIMIT 1` instead of the default's walk over every
    /// closed packet of the kind: `closed_on` is a DATE, so the
    /// admission instant then id break the tie the way `list_jobs`
    /// does, and the answer is deterministic on a busy day.
    ///
    /// The department clause is the listing's (`DepartmentFilter::keeps`,
    /// spelled as the same CASE `list_jobs` binds): the packet's own word
    /// first, its kind's declaration only when it names none.
    async fn newest_closed_job(
        &self,
        kind: &str,
        department: Option<&DepartmentFilter>,
    ) -> Result<Option<Job>, JobsError> {
        let row = sqlx::query_as::<_, JobRow>(
            "SELECT id, kind, workflow_version, subject_kind, subject_id, title, owner_id, status, priority_number AS priority, opened_on, opened_at, due_on, closed_on, metadata, tags, partition \
             FROM jobs WHERE kind = $1 AND status = 'closed' \
               AND ($2::text IS NULL \
                    OR CASE WHEN jsonb_typeof(metadata->'department') = 'string' \
                                 AND metadata->>'department' <> '' \
                            THEN metadata->>'department' = $2 \
                            ELSE kind = ANY($3::text[]) \
                       END) \
             ORDER BY closed_on DESC NULLS LAST, opened_on DESC, created_at DESC, id LIMIT 1",
        )
        .bind(kind)
        .bind(department.map(|d| d.code.as_str()))
        .bind(department.map(|d| d.declaring_kinds.as_slice()))
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok(row.map(row_to_job))
    }

    async fn resolve_job_id_prefix(&self, prefix: &str) -> Result<Vec<JobId>, JobsError> {
        // LIKE on the canonical text form; LIMIT 2 is all the caller
        // needs to tell one match from many, and keeps a short prefix
        // from scanning the table. `%` and `_` cannot appear in the
        // hex-and-hyphen prefix the handler admits, so no escaping is
        // needed — but the prefix is still bound, never interpolated.
        let ids = sqlx::query_scalar::<_, uuid::Uuid>(
            "SELECT id FROM jobs WHERE id::text LIKE $1 || '%' LIMIT 2",
        )
        .bind(prefix)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok(ids.into_iter().map(JobId::from_uuid).collect())
    }

    async fn update_job_at(
        &self,
        job: &Job,
        read: JobStatus,
        now: chrono::DateTime<chrono::Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        self.update_job_expecting_at(job, read, None, now, events)
            .await
    }

    async fn update_job_expecting_at(
        &self,
        job: &Job,
        read: JobStatus,
        expect: Option<&serde_json::Map<String, serde_json::Value>>,
        now: chrono::DateTime<chrono::Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        let (subj_kind, subj_ref) = subject_parts(&job.subject);
        let mut tx = self
            .pool
            .begin_with(LINK_WRITER_BEGIN)
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        let outcome=async {
        let before: Option<(String, i32, serde_json::Value, String)> = sqlx::query_as(
            "SELECT kind,workflow_version,metadata,status FROM jobs WHERE id=$1 FOR UPDATE",
        )
        .bind(*job.id.inner().as_uuid())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        let before = before.ok_or(JobsError::NotFound(job.id))?;
        if !matches!(before.3.as_str(), "closed" | "cancelled")
            && matches!(job.status, JobStatus::Closed | JobStatus::Cancelled) {
            crate::recovery_hold::admit_completion(&before.2, now)?;
        }
        // The writer's precondition, judged on the row locked FOR UPDATE
        // above, so nothing lands between this read and the UPDATE below
        // (backlog 87fe090d: a stale PUT undid a payment written after
        // the door's read).
        if let Some(expect) = expect
            && !crate::step_metadata_write::metadata_still_reads(&before.2, expect)
        {
            return Err(JobsError::JobChanged { id: job.id });
        }
        crate::metadata_immutability::preserve(&before.2, &job.metadata, false)
            .map_err(JobsError::ImmutableMetadata)?;
        let schema: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT metadata_schema FROM workflows WHERE kind=$1 AND version=$2",
        )
        .bind(&before.0)
        .bind(before.1)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| JobsError::Storage(error.to_string()))?;
        if let Some(schema) = schema {
            crate::metadata_immutability::validate_protocol(
                &schema,
                &before.2,
                &job.metadata,
                None,
            )
            .map_err(JobsError::ImmutableMetadata)?;
        }
        crate::packet_budget::admit_whole_row(events, job.status != read, &before.2)
            .map_err(JobsError::OverBudget)?;
        // A row that comes to name a run it did not name before is that
        // run's new delivery, and takes its fence as admission and the
        // PATCH do (backlog 27de9e96). Every other save carries the link
        // it read, or none, and stays outside the lock.
        let link = job.metadata.get(crate::agent_runs::EDGE_KEY);
        let stood = before.2.get(crate::agent_runs::EDGE_KEY);
        if link != stood {
            link_run_in_tx(&mut tx, &before.0, stood, link).await?;
        }
        // `partition` (and its derived `simulated`) and `opened_at`
        // are deliberately absent from the SET list: a Job's origin
        // and the instant it was admitted are decided at admission and
        // never revisited.
        // The storage enforces the immutability rather than trusting
        // every caller to (same rule as rebuild.rs's upsert). `kind`
        // and `workflow_version` are absent for the same reason: they
        // name the protocol the packet was admitted under (backlog
        // b433bdf3), and a version moves only through
        // `repin_workflow_version_at`.
        //
        // A FINISHED STATUS DOES NOT MOVE (backlog 570e72bd): the WHERE
        // is the compare-and-set the job PUT's read-then-judge could not
        // be. A row stored closed or cancelled is written only by a
        // write that keeps that status; anything else matches no row
        // and is named below, never answered as a write that landed.
        // And only by a writer that READ it finished ($14): a writer
        // that read the row open and closes it has lost to a close that
        // committed after its read, and its body would erase what that
        // close stamped (backlog 29a7ea09, the hand close).
        let result = sqlx::query(
            r#"
            UPDATE jobs SET subject_kind = $2, subject_id = $3,
                title = $4, owner_id = $5, status = $6, priority = $7,
                opened_on = $8, due_on = $9, closed_on = $10, metadata = $11,
                tags = $12, updated_at = $13, priority_number = $15
            WHERE id = $1
              AND (status NOT IN ('closed', 'cancelled') OR (status = $6 AND status = $14))
            "#,
        )
        .bind(*job.id.inner().as_uuid())
        .bind(subj_kind)
        .bind(subj_ref)
        .bind(&job.title)
        .bind(&job.owner_id)
        .bind(job_status_str(job.status))
        .bind(priority_str(job.priority))
        .bind(job.opened_on)
        .bind(job.due_on)
        .bind(job.closed_on)
        .bind(&job.metadata)
        .bind(&job.tags)
        .bind(now)
        .bind(job_status_str(read))
        .bind(priority_number(job.priority))
        .execute(&mut *tx)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;

        if result.rows_affected() == 0 {
            // No row matched: either there is none, or it is finished
            // and this write would move its status, or its writer read
            // it before it finished. Read which, in the
            // same transaction, so the refusal names the stored status.
            let stored: Option<String> =
                sqlx::query_scalar("SELECT status FROM jobs WHERE id = $1")
                    .bind(*job.id.inner().as_uuid())
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(|e| JobsError::Storage(e.to_string()))?;
            return Err(match stored {
                Some(status) => JobsError::TerminalJob { id: job.id, status },
                None => JobsError::NotFound(job.id),
            });
        }
        // OUTBOX (phase 2): the caller's events (JOB_UPDATED + status
        // markers) record with the row (the refusals above return
        // pre-recording).
        if matches!(job.status,JobStatus::Cancelled|JobStatus::Closed) {
            reserve_step_write(&mut tx).await?;
            let rows = sqlx::query_as::<_, VersionedStepRow>(&format!("{VERSIONED_STEP_SELECT} WHERE job_id=$1 ORDER BY id FOR UPDATE"))
                .bind(*job.id.inner().as_uuid()).fetch_all(&mut *tx).await
                .map_err(|error| JobsError::Storage(error.to_string()))?;
            let steps = rows.into_iter().map(|row| row_to_step(row.step)).collect::<Result<Vec<_>, _>>()?;
            // Acquire the entire union in one order before releasing any
            // vector; another cancellation may hold overlapping dimensions.
            let names: Vec<String> = sqlx::query_scalar("SELECT DISTINCT a.pool FROM step_resource_allocations a JOIN step_resource_claims c USING(step_id) WHERE c.job_id=$1 AND c.active ORDER BY a.pool")
                .bind(*job.id.inner().as_uuid()).fetch_all(&mut *tx).await
                .map_err(|error| JobsError::Storage(error.to_string()))?;
            for name in names {
                crate::declared_version::lock_and_read_newest(&mut tx, "resource_pools", "name", &name).await.map_err(|error| JobsError::Storage(error.to_string()))?;
            }
            for step in steps {
                crate::flow_resources_pg::release(&mut tx, &step, &step, events, true).await?;
            }
        }
        for event in events {
            boss_events::outbox::record_event_in_tx(&mut tx, event)
                .await
                .map_err(JobsError::Storage)?;
        }
        Ok(())
        }.await;
        crate::flow_resources_pg::finish_write(tx, outcome, "job write").await
    }

    async fn conditional_job_metadata_receipt(
        &self,
        id: &JobId,
        actor: &str,
        command_id: uuid::Uuid,
    ) -> Result<Option<crate::conditional_metadata::Receipt>, JobsError> {
        let receipt:Option<String>=sqlx::query_scalar("SELECT receipt FROM job_metadata_receipts WHERE job_id=$1 AND actor=$2 AND command_id=$3")
            .bind(*id.inner().as_uuid()).bind(actor).bind(command_id).fetch_optional(&self.pool).await.map_err(|error|JobsError::Storage(error.to_string()))?;
        receipt
            .map(|text| {
                serde_json::from_str(&text).map_err(|error| JobsError::Storage(error.to_string()))
            })
            .transpose()
    }

    async fn conditional_job_metadata_receipts(
        &self,
        id: &JobId,
    ) -> Result<Vec<crate::conditional_metadata::Receipt>, JobsError> {
        let receipts: Vec<String> =
            sqlx::query_scalar("SELECT receipt FROM job_metadata_receipts WHERE job_id=$1")
                .bind(*id.inner().as_uuid())
                .fetch_all(&self.pool)
                .await
                .map_err(|error| JobsError::Storage(error.to_string()))?;
        receipts
            .iter()
            .map(|text| {
                serde_json::from_str(text).map_err(|error| JobsError::Storage(error.to_string()))
            })
            .collect()
    }

    async fn conditional_field_receipts(
        &self,
        id: &JobId,
        actor: &str,
        field: &str,
        limit: i64,
    ) -> Result<Vec<crate::conditional_metadata::Receipt>, JobsError> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT receipt FROM job_metadata_receipts WHERE job_id=$1 AND actor=$2
             AND (receipt::jsonb #> '{command,patch}') ? $3 LIMIT $4",
        )
        .bind(*id.inner().as_uuid())
        .bind(actor)
        .bind(field)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|error| JobsError::Storage(error.to_string()))?;
        rows.into_iter()
            .map(|receipt| {
                serde_json::from_str(&receipt)
                    .map_err(|error| JobsError::Storage(error.to_string()))
            })
            .collect()
    }

    async fn conditional_job_metadata_decision_at(
        &self,
        id: &JobId,
        command: &crate::conditional_metadata::Command,
        judged_on: Option<&Job>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::conditional_metadata::Outcome, JobsError> {
        command
            .validate()
            .map_err(|e| JobsError::Storage(e.into()))?;
        let mut tx = self
            .pool
            .begin_with(LINK_WRITER_BEGIN)
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        // Lock the packet BEFORE checking receipts: same-packet retries
        // serialize even when their receipt row does not exist yet.
        let row = sqlx::query_as::<_, JobRow>("SELECT id, kind, workflow_version, subject_kind, subject_id, title, owner_id, status, priority_number AS priority, opened_on, opened_at, due_on, closed_on, metadata, tags, partition FROM jobs WHERE id=$1 FOR UPDATE")
            .bind(*id.inner().as_uuid()).fetch_optional(&mut *tx).await.map_err(|e| JobsError::Storage(e.to_string()))?.ok_or(JobsError::NotFound(*id))?;
        let current = row_to_job(row);
        let actor = stamp.actor().to_string();
        let stored: Option<String> = sqlx::query_scalar("SELECT receipt FROM job_metadata_receipts WHERE job_id=$1 AND actor=$2 AND command_id=$3")
            .bind(*id.inner().as_uuid()).bind(&actor).bind(command.idempotency_key)
            .fetch_optional(&mut *tx).await.map_err(|e| JobsError::Storage(e.to_string()))?;
        if let Some(stored) = stored {
            let prior: crate::conditional_metadata::Receipt =
                serde_json::from_str(&stored).map_err(|e| JobsError::Storage(e.to_string()))?;
            return if &prior.command == command {
                Ok(crate::conditional_metadata::Outcome {
                    receipt: prior,
                    applied: false,
                })
            } else {
                Err(JobsError::JobChanged { id: *id })
            };
        }
        if !command.matches(&current)
            || judged_on.is_some_and(|read| {
                read.status != current.status || read.metadata != current.metadata
            })
        {
            return Err(JobsError::JobChanged { id: *id });
        }
        // A command may write the link too (backlog 27de9e96). Its fence
        // is a job row, so it is taken before the step row below.
        let edge = crate::agent_runs::EDGE_KEY;
        link_run_in_tx(
            &mut tx,
            &current.kind,
            current.metadata.get(edge),
            command.patch.get(edge),
        )
        .await?;
        if let Some(expected) = &command.expected_step {
            let step: Option<(String, serde_json::Value)> = sqlx::query_as(
                "SELECT status, metadata FROM steps WHERE id=$1 AND job_id=$2 FOR UPDATE",
            )
            .bind(*expected.id.inner().as_uuid())
            .bind(*id.inner().as_uuid())
            .fetch_optional(&mut *tx)
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
            if !step.is_some_and(|(status, metadata)| {
                status == step_status_str(expected.status) && expected.matches(&metadata)
            }) {
                return Err(JobsError::JobChanged { id: *id });
            }
        }
        // A gate attempt id is judged fresh against the history read HERE,
        // under the row lock every conditional write takes first, so no
        // receipt can commit between the read and this write (backlog
        // 301b9060). Other commands pay no read.
        if command.patch.contains_key(crate::gate_reservation::ATTEMPT) {
            let receipts: Vec<String> =
                sqlx::query_scalar("SELECT receipt FROM job_metadata_receipts WHERE job_id=$1")
                    .bind(*id.inner().as_uuid())
                    .fetch_all(&mut *tx)
                    .await
                    .map_err(|e| JobsError::Storage(e.to_string()))?;
            let receipts = receipts
                .iter()
                .map(|text| serde_json::from_str(text))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| JobsError::Storage(e.to_string()))?;
            crate::gate_reservation::refuse_a_written_attempt_id(
                command,
                &crate::gate_reservation::attempt_ids_written(&receipts),
            )
            .map_err(JobsError::ImmutableMetadata)?;
        }
        let job = command.apply(&current)?;
        if !command.immutable_keys.is_empty() || !command.guarded_keys.is_empty() {
            let schema: Option<serde_json::Value> = sqlx::query_scalar(
                "SELECT metadata_schema FROM workflows WHERE kind=$1 AND version=$2 AND status IN ('active','retired')",
            ).bind(&current.kind).bind(current.workflow_version)
                .fetch_optional(&mut *tx).await.map_err(|error| JobsError::Storage(error.to_string()))?;
            crate::metadata_immutability::validate_protocol(
                &schema.ok_or_else(|| {
                    JobsError::ImmutableMetadata(
                        "published pinned first-binding declaration is unavailable".into(),
                    )
                })?,
                &current.metadata,
                &job.metadata,
                Some(command),
            )
            .map_err(JobsError::ImmutableMetadata)?;
        }
        let (receipt, pair) = crate::conditional_metadata::recorded_pair(stamp, command, job)?;
        crate::conditional_metadata::admit_events(&pair, &current.metadata)?;
        sqlx::query("UPDATE jobs SET metadata=$2, updated_at=$3 WHERE id=$1")
            .bind(*id.inner().as_uuid())
            .bind(&receipt.job.metadata)
            .bind(stamp.timestamp)
            .execute(&mut *tx)
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        sqlx::query("INSERT INTO job_metadata_receipts (job_id,actor,command_id,receipt) VALUES ($1,$2,$3,$4)")
            .bind(*id.inner().as_uuid()).bind(&receipt.actor).bind(command.idempotency_key)
            .bind(serde_json::to_string(&receipt).map_err(|e| JobsError::Storage(e.to_string()))?)
            .execute(&mut *tx).await.map_err(|e| JobsError::Storage(e.to_string()))?;
        for event in pair {
            boss_events::outbox::record_event_in_tx(&mut tx, &event)
                .await
                .map_err(JobsError::Storage)?;
        }
        tx.commit()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok(crate::conditional_metadata::Outcome {
            receipt,
            applied: true,
        })
    }

    async fn merge_job_metadata_at(
        &self,
        id: &JobId,
        patch: &serde_json::Map<String, serde_json::Value>,
        judged_on: Option<&Job>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<Job, JobsError> {
        self.merge_job_metadata_expecting_at(id, patch, judged_on, None, stamp)
            .await
    }

    async fn merge_job_metadata_expecting_at(
        &self,
        id: &JobId,
        patch: &serde_json::Map<String, serde_json::Value>,
        judged_on: Option<&Job>,
        expect: Option<&serde_json::Map<String, serde_json::Value>>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<Job, JobsError> {
        self.merge_job_metadata_with_event_at(id, patch, judged_on, expect, stamp, None)
            .await
    }

    async fn merge_job_metadata_with_event_at(
        &self,
        id: &JobId,
        patch: &serde_json::Map<String, serde_json::Value>,
        judged_on: Option<&Job>,
        expect: Option<&serde_json::Map<String, serde_json::Value>>,
        stamp: &boss_core::publisher::EventStamp,
        extra_event: Option<&boss_core::event::Event>,
    ) -> Result<Job, JobsError> {
        let mut tx = self
            .pool
            .begin_with(LINK_WRITER_BEGIN)
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        // A merge judged on a read lands only on that read (finding B
        // of the review of car 06973644): the row is read under its
        // lock, parsed as the caller's copy was, and a moved status or
        // metadata refuses before anything is written. The lock holds
        // to the UPDATE below, so nothing lands between the two. The
        // metadata it found is what the packet budget judges growth
        // against (backlog 4f8783fb).
        let (kind, found, removals, upserts) = {
            let row = sqlx::query_as::<_, JobRow>(
                "SELECT id, kind, workflow_version, subject_kind, subject_id, title, owner_id, status, priority_number AS priority, opened_on, opened_at, due_on, closed_on, metadata, tags, partition FROM jobs WHERE id = $1 FOR UPDATE",
            )
            .bind(*id.inner().as_uuid())
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
            let Some(row) = row else {
                return Err(JobsError::NotFound(*id));
            };
            let current = row_to_job(row);
            let effective =
                crate::rescope::effective_patch(&current.kind, &current.metadata, patch);
            let patch = effective.as_ref();
            crate::metadata_immutability::patch(&current.metadata, patch)
                .map_err(JobsError::ImmutableMetadata)?;
            let schema:Option<serde_json::Value>=sqlx::query_scalar("SELECT metadata_schema FROM workflows WHERE kind=$1 AND version=$2 AND status IN ('active','retired')")
                .bind(&current.kind).bind(current.workflow_version).fetch_optional(&mut *tx).await.map_err(|error|JobsError::Storage(error.to_string()))?;
            if let Some(schema) = schema {
                crate::metadata_immutability::validate_protocol_patch(
                    &schema,
                    &current.metadata,
                    patch,
                )
                .map_err(JobsError::ImmutableMetadata)?;
            }
            if judged_on.is_some_and(|read| {
                current.status != read.status || current.metadata != read.metadata
            }) {
                return Err(JobsError::JobChanged { id: *id });
            }
            // The writer's precondition, on the same locked row (87fe090d).
            if expect.is_some_and(|expect| {
                !crate::step_metadata_write::metadata_still_reads(&current.metadata, expect)
            }) {
                return Err(JobsError::JobChanged { id: *id });
            }
            // A finished packet holds no scratch (backlog 4f8783fb):
            // judged on the locked row, so none lands after the close.
            if matches!(current.status, JobStatus::Closed | JobStatus::Cancelled)
                && crate::scratch::writes_scratch(patch)
            {
                return Err(JobsError::TerminalJob {
                    id: *id,
                    status: job_status_str(current.status).to_string(),
                });
            }
            let removals: Vec<String> = patch
                .iter()
                .filter(|(_, v)| v.is_null())
                .map(|(k, _)| k.clone())
                .collect();
            let upserts: serde_json::Map<String, serde_json::Value> = patch
                .iter()
                .filter(|(_, v)| !v.is_null())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            (current.kind, current.metadata, removals, upserts)
        };
        // An adoption names a run on a standing packet (`boss dispatch
        // --started`): that link takes the run's fence too (ea0b576b).
        let edge = crate::agent_runs::EDGE_KEY;
        link_run_in_tx(&mut tx, &kind, found.get(edge), upserts.get(edge)).await?;
        // ONE statement is the atomicity: the merge happens against
        // the row as it stands at write time, never against a copy a
        // caller fetched earlier. The CASE folds a non-object metadata
        // (jsonb null, or a fresh row) to `{}` so `||` concatenates
        // instead of erroring; `- text[]` is the null-removes half.
        let row = sqlx::query_as::<_, JobRow>(
            r#"
            UPDATE jobs SET
                metadata = (CASE WHEN jsonb_typeof(metadata) = 'object'
                                 THEN metadata ELSE '{}'::jsonb END
                            || $2::jsonb) - $3::text[],
                updated_at = $4
            WHERE id = $1
            RETURNING id, kind, workflow_version, subject_kind, subject_id, title, owner_id,
                      status, priority_number AS priority, opened_on, opened_at, due_on, closed_on, metadata, tags, partition
            "#,
        )
        .bind(*id.inner().as_uuid())
        .bind(serde_json::Value::Object(upserts))
        .bind(&removals)
        .bind(stamp.timestamp)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        let Some(row) = row else {
            return Err(JobsError::NotFound(*id));
        };
        let job = row_to_job(row);
        // OUTBOX (phase 2): the JOB_UPDATED state event is built from
        // the POST-merge row this transaction just produced — the
        // rebuild consumes it as full row state, so it must be the
        // row, not an optimistic copy — and records with it. A merge
        // that grows a packet past its budget is refused here, and the
        // dropped transaction takes the UPDATE back with it.
        let event = stamp.event(
            crate::events::JOB_UPDATED,
            serde_json::to_value(&job).unwrap_or_default(),
        );
        crate::packet_budget::admit_against(&event, &found).map_err(JobsError::OverBudget)?;
        boss_events::outbox::record_event_in_tx(&mut tx, &event)
            .await
            .map_err(JobsError::Storage)?;
        if let Some(extra_event) = extra_event {
            crate::packet_budget::admit(extra_event, false).map_err(JobsError::OverBudget)?;
            boss_events::outbox::record_event_in_tx(&mut tx, extra_event)
                .await
                .map_err(JobsError::Storage)?;
        }
        tx.commit()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok(job)
    }

    async fn externalise_job_evidence_at(
        &self,
        id: &JobId,
        prepared: &std::collections::BTreeMap<String, serde_json::Value>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::externalise::Externalised, JobsError> {
        let storage = |e: sqlx::Error| JobsError::Storage(e.to_string());
        let mut tx = self.pool.begin().await.map_err(storage)?;
        // The row is read under its lock and the lock holds to the
        // UPDATE, so the values the references are judged against are the
        // values this write replaces.
        let row = sqlx::query_as::<_, JobRow>(
            "SELECT id, kind, workflow_version, subject_kind, subject_id, title, owner_id, status, priority_number AS priority, opened_on, opened_at, due_on, closed_on, metadata, tags, partition FROM jobs WHERE id = $1 FOR UPDATE",
        )
        .bind(*id.inner().as_uuid())
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?;
        let Some(row) = row else {
            return Err(JobsError::NotFound(*id));
        };
        let current = row_to_job(row);
        let protocol: Option<(serde_json::Value, serde_json::Value)> = sqlx::query_as(
            "SELECT metadata_schema, steps FROM workflows WHERE kind=$1 AND version=$2 AND status IN ('active','retired')",
        )
        .bind(&current.kind)
        .bind(current.workflow_version)
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?;
        let protocol = protocol.map(|(schema, steps)| crate::externalise::PinnedProtocol {
            schema,
            steps: steps.to_string(),
        });
        let Some(write) =
            crate::externalise::prepare_for_door(protocol.as_ref(), &current, prepared, stamp)
                .map_err(|refusal| JobsError::Externalisation(Box::new(refusal)))?
        else {
            return Ok(crate::externalise::Externalised {
                job: current,
                moved: Vec::new(),
            });
        };
        let moved = crate::externalise::moved_keys(&write.event.payload)
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        // Only the moved keys are written: the merge lands on the row as
        // it stands, so no other key can be put back to a copy of it.
        let swapped: serde_json::Map<String, serde_json::Value> = moved
            .iter()
            .filter_map(|key| prepared.get_key_value(key))
            .map(|(key, reference)| (key.clone(), reference.clone()))
            .collect();
        let row = sqlx::query_as::<_, JobRow>(
            r#"
            UPDATE jobs SET metadata = metadata || $2::jsonb, updated_at = $3
            WHERE id = $1
            RETURNING id, kind, workflow_version, subject_kind, subject_id, title, owner_id,
                      status, priority_number AS priority, opened_on, opened_at, due_on, closed_on, metadata, tags, partition
            "#,
        )
        .bind(*id.inner().as_uuid())
        .bind(serde_json::Value::Object(swapped))
        .bind(stamp.timestamp)
        .fetch_one(&mut *tx)
        .await
        .map_err(storage)?;
        // The event carries the PREPARED row, and the replay rebuilds the
        // packet from it: a row that came back any other way must not
        // commit beside it.
        let job = row_to_job(row);
        if job != write.job {
            return Err(JobsError::JobChanged { id: *id });
        }
        boss_events::outbox::record_event_in_tx(&mut tx, &write.event)
            .await
            .map_err(JobsError::Storage)?;
        tx.commit().await.map_err(storage)?;
        Ok(crate::externalise::Externalised { job, moved })
    }

    async fn set_priority_at(
        &self,
        id: &JobId,
        to: boss_core::job::Priority,
        why: &str,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::priority::PriorityMove, JobsError> {
        self.set_priority_expecting_at(id, to, why, None, stamp)
            .await
    }

    async fn set_priority_expecting_at(
        &self,
        id: &JobId,
        to: boss_core::job::Priority,
        why: &str,
        expected: Option<&crate::priority::PriorityExpectation>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::priority::PriorityMove, JobsError> {
        self.set_priority_raising_parent_at(id, to, why, expected, None, None, stamp)
            .await
    }

    async fn set_priority_raising_parent_at(
        &self,
        id: &JobId,
        to: boss_core::job::Priority,
        why: &str,
        expected: Option<&crate::priority::PriorityExpectation>,
        parent: Option<&JobId>,
        over: Option<&crate::priority::OverBound>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::priority::PriorityMove, JobsError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        // ONE LOCK ORDER (backlog 227e8b8a). The member's unlocked row
        // names the bundle parent it waits on; that parent, the one the
        // caller named, and the member are then locked in ONE statement
        // in id order, so this write and a concurrent move of the
        // parent (or of a sibling member) take shared rows in the same
        // order and cannot deadlock. Every row is read under its lock
        // and the locks hold to the UPDATEs, so each `from` is the
        // priority its write replaces and each list it appends to is the
        // list as it stands (backlog eb26059d).
        let peeked: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT metadata FROM jobs WHERE id = $1")
                .bind(*id.inner().as_uuid())
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| JobsError::Storage(e.to_string()))?;
        let Some(peeked) = peeked else {
            return Err(JobsError::NotFound(*id));
        };
        let candidate = crate::item_bundle::waiting_parent(&peeked);
        let mut ids: Vec<uuid::Uuid> = [Some(id), candidate.as_ref(), parent]
            .into_iter()
            .flatten()
            .map(|id| *id.inner().as_uuid())
            .collect();
        ids.sort();
        ids.dedup();
        let locked: Vec<Job> = sqlx::query_as::<_, JobRow>(
            "SELECT id, kind, workflow_version, subject_kind, subject_id, title, owner_id, status, priority_number AS priority, opened_on, opened_at, due_on, closed_on, metadata, tags, partition FROM jobs WHERE id = ANY($1) ORDER BY id FOR UPDATE",
        )
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?
        .into_iter()
        .map(row_to_job)
        .collect();
        let Some(current) = locked.iter().find(|job| job.id == *id).cloned() else {
            return Err(JobsError::NotFound(*id));
        };
        if matches!(current.status, JobStatus::Closed | JobStatus::Cancelled) {
            return Err(JobsError::TerminalJob {
                id: *id,
                status: job_status_str(current.status).to_string(),
            });
        }
        if expected.is_some_and(|expected| !expected.matches(&current)) {
            return Err(JobsError::JobChanged { id: *id });
        }
        let from = current.priority;
        if from == to && !crate::priority::reaffirms(to).map_err(JobsError::Storage)? {
            return Ok(crate::priority::PriorityMove {
                job: current,
                from,
                changed: false,
                parent: None,
            });
        }
        let waits_on = crate::item_bundle::waiting_parent(&current.metadata);
        if crate::priority::more_pressing(to, from) && waits_on != candidate {
            // A raise whose bundle edge moved between the read that
            // chose the locks and the locks: the parent it now names is
            // not held, so nothing is judged on it.
            return Err(JobsError::JobChanged { id: *id });
        }
        let rising = waits_on
            .and_then(|parent_id| locked.iter().find(|job| job.id == parent_id))
            .filter(|parent_row| crate::priority::parent_must_rise(&current, to, parent_row))
            .cloned();
        if let Some(parent_row) = &rising
            && parent != Some(&parent_row.id)
        {
            // The parent must rise and the caller was not authorised
            // to raise it: the whole move refuses, nothing written.
            return Err(JobsError::JobChanged { id: *id });
        }
        let job = priority_move_in(&mut tx, &current, to, why, over, stamp).await?;
        let raised = match rising {
            Some(parent_row) => Some(crate::priority::ParentRaise {
                from: parent_row.priority,
                job: priority_move_in(
                    &mut tx,
                    &parent_row,
                    to,
                    &crate::priority::parent_why(id, to),
                    over,
                    &stamp.clone().with_partition(parent_row.partition),
                )
                .await?,
            }),
            None => None,
        };
        tx.commit()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok(crate::priority::PriorityMove {
            job,
            from,
            changed: true,
            parent: raised,
        })
    }

    async fn close_job_at(
        &self,
        id: &JobId,
        closed_on: chrono::NaiveDate,
        owned: &serde_json::Map<String, serde_json::Value>,
        stamp: &boss_core::publisher::EventStamp,
        markers: &(dyn for<'j> Fn(&'j Job) -> Vec<boss_core::event::Event> + Send + Sync),
    ) -> Result<Option<Job>, JobsError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        let before: Option<(String, i32, serde_json::Value, String)> = sqlx::query_as(
            "SELECT kind,workflow_version,metadata,status FROM jobs WHERE id=$1 FOR UPDATE",
        )
        .bind(*id.inner().as_uuid())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        // The scratch keys the close purges (backlog 4f8783fb,
        // 2026-11-24), read off the row locked FOR UPDATE above, which
        // the lock holds to the UPDATE below — so the list is the row's
        // as it stands at the write, and the UPDATE removes exactly it.
        let mut purged = Vec::new();
        if let Some(before) = before {
            if before.3 == "open" {
                crate::recovery_hold::admit_completion(&before.2, stamp.timestamp)?;
            }
            crate::metadata_immutability::patch(&before.2, owned)
                .map_err(JobsError::ImmutableMetadata)?;
            let mut after = before.2.as_object().cloned().unwrap_or_default();
            after.extend(
                owned
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone())),
            );
            let (after, scratch) = crate::scratch::purged(after);
            purged = scratch;
            let schema: Option<serde_json::Value> = sqlx::query_scalar(
                "SELECT metadata_schema FROM workflows WHERE kind=$1 AND version=$2",
            )
            .bind(&before.0)
            .bind(before.1)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
            if let Some(schema) = schema {
                crate::metadata_immutability::validate_protocol(
                    &schema,
                    &before.2,
                    &serde_json::Value::Object(after),
                    None,
                )
                .map_err(JobsError::ImmutableMetadata)?;
            }
        }
        // ONE statement is both halves of the contract. The merge is
        // `merge_job_metadata_at`'s — against the row as it stands, so
        // a key another writer merged after this closer read the row
        // survives (29a7ea09). The `status = 'open'` guard is the
        // compare-and-set: a closer whose copy predates another close
        // matches no row, so it cannot write a closed row back over it.
        // `- $5` is the scratch purge.
        let row = sqlx::query_as::<_, JobRow>(
            r#"
            UPDATE jobs SET
                status = 'closed',
                closed_on = $2,
                metadata = ((CASE WHEN jsonb_typeof(metadata) = 'object'
                                  THEN metadata ELSE '{}'::jsonb END) || $3::jsonb) - $5::text[],
                updated_at = $4
            WHERE id = $1 AND status = 'open'
            RETURNING id, kind, workflow_version, subject_kind, subject_id, title, owner_id,
                      status, priority_number AS priority, opened_on, opened_at, due_on, closed_on, metadata, tags, partition
            "#,
        )
        .bind(*id.inner().as_uuid())
        .bind(closed_on)
        .bind(serde_json::Value::Object(owned.clone()))
        .bind(stamp.timestamp)
        .bind(&purged)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        let Some(row) = row else {
            // No open row: either there is no such packet, or it is
            // already closed / cancelled / draft and this close lost.
            let exists =
                sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM jobs WHERE id = $1)")
                    .bind(*id.inner().as_uuid())
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|e| JobsError::Storage(e.to_string()))?;
            return if exists {
                Ok(None)
            } else {
                Err(JobsError::NotFound(*id))
            };
        };
        let job = row_to_job(row);
        // OUTBOX (phase 2): the state event is the POST-close row — the
        // rebuild replays it as full row state, so one built from the
        // caller's copy would replay the very loss this write refuses —
        // then the caller's markers, built from that same row, all in
        // the write's transaction.
        // A close is never refused by the packet budget — the reserve
        // under it exists for exactly this write (backlog 4f8783fb) — and
        // a packet already over the bound, which no whole-row event can
        // carry, closes on the bounded delta naming its row's digest
        // (backlog b96df4f8) rather than standing open for good.
        let mut events = vec![
            crate::packet_budget::close_event_purging(stamp, &job, owned, &purged)
                .map_err(JobsError::OverBudget)?,
        ];
        events.extend(markers(&job));
        for event in &events {
            boss_events::outbox::record_event_in_tx(&mut tx, event)
                .await
                .map_err(JobsError::Storage)?;
        }
        tx.commit()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok(Some(job))
    }

    async fn accept_evidence_receipt_at(
        &self,
        request: &crate::agent_runs::evidence_only::AcceptanceRequest,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::agent_runs::evidence_only::Acceptance, JobsError> {
        use crate::agent_runs::evidence_only::Acceptance;

        // Named, not left to the server's default: the count after the
        // run's lock must read what committed while it waited.
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
        match accept_evidence_receipt_in(&mut tx, request, stamp).await {
            Ok(answer) if !matches!(answer, Acceptance::Accepted(_)) => {
                tx.rollback()
                    .await
                    .map_err(|error| JobsError::Storage(error.to_string()))?;
                Ok(answer)
            }
            outcome => {
                crate::flow_resources_pg::finish_write(tx, outcome, "evidence receipt").await
            }
        }
    }

    async fn transfer_car_review_at(
        &self,
        request: &crate::car_release::transfer_write::Request<'_>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<serde_json::Value, JobsError> {
        use crate::car_release::transfer_write::{prepare_commit, replay};

        let storage = |error: sqlx::Error| JobsError::Storage(error.to_string());
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
            .await
            .map_err(storage)?;
        let outcome = async {
            sqlx::query("LOCK TABLE jobs IN ROW EXCLUSIVE MODE")
                .execute(&mut *tx).await.map_err(storage)?;
            reserve_step_write(&mut tx).await?;
            let car = job_locked(&mut tx, &request.car, "FOR UPDATE").await?
                .ok_or(JobsError::NotFound(request.car))?;
            let run = job_locked(&mut tx, &request.run, "FOR SHARE").await?;
            let steps = all_steps_locked(&mut tx, &request.car, "FOR UPDATE").await?;
            if let Some(receipt) = replay(&steps, request.run)? {
                return Ok(receipt);
            }
            let run = run.ok_or(JobsError::NotFound(request.run))?;
            let run_steps = all_steps_locked(&mut tx, &request.run, "FOR SHARE").await?;
            let history = car_transfer_history(&mut tx, request.car, request.run).await?;
            let write = prepare_commit(request, (&car, &steps), (&run, &run_steps), history, stamp)?;
            for step in [&write.review, &write.release] {
                preserve_first_records(&mut tx, &step.id, &step.metadata).await?;
                let stored = sqlx::query_as::<_, VersionedStepRow>(
                    "UPDATE steps SET status = $2, metadata = $3, completed_on = $4,
                            completed_by = $5, completed_at = $6, updated_at = $7,
                            became_ready_at = COALESCE(became_ready_at, CASE
                                WHEN $2 = 'ready' THEN $7
                            END)
                       WHERE id = $1
                       RETURNING id, job_id, kind, title, spec_slug, assignee_id, status, sort_order,
                                 blocked_by, sign_offs_required, assurance_required, sign_offs, fields,
                                 completed_on, metadata, notes, step_plugin_version, embedded_job,
                                 completed_by, completed_at, xmin::text::bigint AS row_version",
                )
                .bind(*step.id.inner().as_uuid())
                .bind(step_status_str(step.status))
                .bind(&step.metadata)
                .bind(step.completed_on)
                .bind(step.completed_by.as_ref().map(ToString::to_string))
                .bind(step.completed_at)
                .bind(stamp.timestamp)
                .fetch_one(&mut *tx).await.map_err(storage)?;
                if row_to_step(stored.step)? != *step {
                    return Err(JobsError::StepChanged { id: step.id });
                }
            }
            for event in &write.events {
                crate::packet_budget::admit(event, true).map_err(JobsError::OverBudget)?;
                boss_events::outbox::record_event_in_tx(&mut tx, event).await.map_err(JobsError::Storage)?;
            }
            Ok(write.receipt)
        }.await;
        crate::flow_resources_pg::finish_write(tx, outcome, "car review transfer").await
    }

    async fn append_step_correction_at(
        &self,
        id: &JobId,
        entry: &serde_json::Value,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<(Job, usize), JobsError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        // ONE statement is the atomicity, as in `merge_job_metadata_at`:
        // the append happens against the row as it stands at write
        // time, so two corrections landing together both survive. The
        // CASEs fold a non-object metadata and a non-list under the key
        // to empty, the rule `corrections::appended` states in Rust.
        let row = sqlx::query_as::<_, JobRow>(
            r#"
            UPDATE jobs SET
                metadata = (CASE WHEN jsonb_typeof(metadata) = 'object'
                                 THEN metadata ELSE '{}'::jsonb END)
                           || jsonb_build_object(
                                'corrections',
                                (CASE WHEN jsonb_typeof(metadata -> 'corrections') = 'array'
                                      THEN metadata -> 'corrections' ELSE '[]'::jsonb END)
                                || jsonb_build_array($2::jsonb)),
                updated_at = $3
            WHERE id = $1
            RETURNING id, kind, workflow_version, subject_kind, subject_id, title, owner_id,
                      status, priority_number AS priority, opened_on, opened_at, due_on, closed_on, metadata, tags, partition
            "#,
        )
        .bind(*id.inner().as_uuid())
        .bind(entry.clone())
        .bind(stamp.timestamp)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        let Some(row) = row else {
            return Err(JobsError::NotFound(*id));
        };
        let job = row_to_job(row);
        // Our entry is the last one: RETURNING is the row as THIS
        // update left it, under its row lock.
        let index = crate::corrections::list(&job.metadata)
            .len()
            .saturating_sub(1);
        let updated = stamp.event(
            crate::events::JOB_UPDATED,
            serde_json::to_value(&job).unwrap_or_default(),
        );
        let corrected = stamp.event(
            crate::events::STEP_CORRECTED,
            crate::corrections::corrected_payload(&id.to_string(), entry, index),
        );
        // An append only ever grows the packet, so it meets the budget
        // (backlog 4f8783fb); refused, the dropped transaction takes the
        // UPDATE back.
        crate::packet_budget::admit(&updated, true).map_err(JobsError::OverBudget)?;
        for event in [&updated, &corrected] {
            boss_events::outbox::record_event_in_tx(&mut tx, event)
                .await
                .map_err(JobsError::Storage)?;
        }
        tx.commit()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok((job, index))
    }

    async fn append_input_classification_at(
        &self,
        id: &JobId,
        entry: &serde_json::Value,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<(Job, usize), JobsError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        // The corrections append's one statement, on the other reserved
        // list (design e72dc7c9): the append happens against the row as it
        // stands, so two classifications landing together both survive.
        let row = sqlx::query_as::<_, JobRow>(
            r#"
            UPDATE jobs SET
                metadata = (CASE WHEN jsonb_typeof(metadata) = 'object'
                                 THEN metadata ELSE '{}'::jsonb END)
                           || jsonb_build_object(
                                'input_classifications',
                                (CASE WHEN jsonb_typeof(metadata -> 'input_classifications') = 'array'
                                      THEN metadata -> 'input_classifications' ELSE '[]'::jsonb END)
                                || jsonb_build_array($2::jsonb)),
                updated_at = $3
            WHERE id = $1
            RETURNING id, kind, workflow_version, subject_kind, subject_id, title, owner_id,
                      status, priority_number AS priority, opened_on, opened_at, due_on, closed_on, metadata, tags, partition
            "#,
        )
        .bind(*id.inner().as_uuid())
        .bind(entry.clone())
        .bind(stamp.timestamp)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        let Some(row) = row else {
            return Err(JobsError::NotFound(*id));
        };
        let job = row_to_job(row);
        let index = job
            .metadata
            .get(crate::execution_inputs::CLASSIFICATIONS_KEY)
            .and_then(serde_json::Value::as_array)
            .map_or(0, |list| list.len().saturating_sub(1));
        let updated = stamp.event(
            crate::events::JOB_UPDATED,
            serde_json::to_value(&job).unwrap_or_default(),
        );
        let classified = stamp.event(
            crate::events::JOB_INPUT_CLASSIFIED,
            crate::execution_inputs::classified_payload(&id.to_string(), entry, index),
        );
        // An append only ever grows the packet (backlog 4f8783fb).
        crate::packet_budget::admit(&updated, true).map_err(JobsError::OverBudget)?;
        for event in [&updated, &classified] {
            boss_events::outbox::record_event_in_tx(&mut tx, event)
                .await
                .map_err(JobsError::Storage)?;
        }
        tx.commit()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok((job, index))
    }

    async fn list_estate_nodes(&self) -> Result<Vec<crate::port::EstateNode>, JobsError> {
        let rows = sqlx::query_as::<_, EstateNodeRow>(
            r#"
            SELECT n.id, n.label, n.address, n.role, n.cpu, n.memory_gb, n.disk_gb, n.notes,
                   (n.retired_at IS NOT NULL) AS retired, n.disks,
                   COALESCE(
                       (SELECT array_agg(r.role ORDER BY r.role COLLATE "C") FROM node_roles r WHERE r.node_id = n.id),
                       ARRAY[]::text[]
                   ) AS roles
            FROM nodes n
            ORDER BY n.role COLLATE "C", n.id COLLATE "C"
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        rows.into_iter()
            .map(|r| {
                // A stored list that is not the declared shape is a
                // storage fault, said by node — never read as no disks.
                let disks = serde_json::from_value(r.disks).map_err(|e| {
                    JobsError::Storage(format!("node {}: nodes.disks does not read: {e}", r.id))
                })?;
                Ok(crate::port::EstateNode {
                    id: r.id,
                    label: r.label,
                    address: r.address,
                    role: r.role,
                    roles: r.roles,
                    cpu: r.cpu,
                    memory_gb: r.memory_gb,
                    disk_gb: r.disk_gb,
                    notes: r.notes,
                    retired: r.retired,
                    disks,
                })
            })
            .collect()
    }

    async fn declare_estate_nodes(
        &self,
        declared: &[crate::port::EstateNodeInput],
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::port::EstateBatchOutcome, JobsError> {
        declared
            .iter()
            .try_for_each(crate::port::validate_estate_disk_capacity)
            .map_err(JobsError::Storage)?;
        crate::port::validate_estate_node_ids(declared).map_err(JobsError::Storage)?;
        let storage = |e: sqlx::Error| JobsError::Storage(e.to_string());
        let mut tx = self.pool.begin().await.map_err(storage)?;
        let mut inserted = 0;
        let mut updated = 0;
        let mut roles_inserted = 0;
        let json = |d: &[crate::port::EstateDisk]| {
            serde_json::to_value(d).map_err(|e| JobsError::Storage(e.to_string()))
        };
        for n in declared {
            let node_new = sqlx::query(
                "INSERT INTO nodes (id, label, address, role, cpu, memory_gb, disk_gb, notes, disks) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
                 ON CONFLICT (id) DO NOTHING",
            )
            .bind(&n.id)
            .bind(&n.label)
            .bind(&n.address)
            .bind(&n.role)
            .bind(n.cpu)
            .bind(n.memory_gb)
            .bind(n.disk_gb)
            .bind(&n.notes)
            .bind(json(n.disks.as_deref().unwrap_or_default())?)
            .execute(&mut *tx)
            .await
            .map_err(storage)?
            .rows_affected()
                > 0;
            if node_new {
                // The identity row, so a Job may name the node as its
                // subject — 144's own projection rule.
                sqlx::query(
                    "INSERT INTO subjects (kind, id, label) VALUES ('node', $1, $2) \
                     ON CONFLICT (kind, id) DO NOTHING",
                )
                .bind(&n.id)
                .bind(&n.label)
                .execute(&mut *tx)
                .await
                .map_err(storage)?;
                inserted += 1;
            }
            // Serialize the comparison with concurrent declarations so
            // an identical repeat cannot emit a second change fact.
            let disk = if !node_new && n.disk_gb.is_some() {
                let before: Option<i32> =
                    sqlx::query_scalar("SELECT disk_gb FROM nodes WHERE id = $1 FOR UPDATE")
                        .bind(&n.id)
                        .fetch_one(&mut *tx)
                        .await
                        .map_err(storage)?;
                crate::port::estate_disk_change(before, n.disk_gb)
            } else {
                None
            };
            if let Some(change) = &disk {
                sqlx::query("UPDATE nodes SET disk_gb = $2 WHERE id = $1")
                    .bind(&n.id)
                    .bind(change.after)
                    .execute(&mut *tx)
                    .await
                    .map_err(storage)?;
            }
            // The declared drives, compared and refreshed the same way
            // (backlog ba0b7308), under the same row lock.
            let disks = match (&n.disks, node_new) {
                (Some(declared), false) => {
                    let before: serde_json::Value =
                        sqlx::query_scalar("SELECT disks FROM nodes WHERE id = $1 FOR UPDATE")
                            .bind(&n.id)
                            .fetch_one(&mut *tx)
                            .await
                            .map_err(storage)?;
                    let before: Vec<crate::port::EstateDisk> = serde_json::from_value(before)
                        .map_err(|e| {
                            JobsError::Storage(format!(
                                "node {}: nodes.disks does not read: {e}",
                                n.id
                            ))
                        })?;
                    crate::port::estate_disks_change(&before, Some(declared))
                }
                _ => None,
            };
            if let Some(change) = &disks {
                sqlx::query("UPDATE nodes SET disks = $2 WHERE id = $1")
                    .bind(&n.id)
                    .bind(json(&change.after)?)
                    .execute(&mut *tx)
                    .await
                    .map_err(storage)?;
            }
            if disk.is_some() || disks.is_some() {
                updated += 1;
            }
            let mut landed_roles = Vec::new();
            for r in &n.roles {
                let role_new = sqlx::query(
                    "INSERT INTO node_roles (node_id, role) VALUES ($1, $2) \
                     ON CONFLICT (node_id, role) DO NOTHING",
                )
                .bind(&n.id)
                .bind(r)
                .execute(&mut *tx)
                .await
                .map_err(storage)?
                .rows_affected()
                    > 0;
                if role_new {
                    landed_roles.push(r.clone());
                }
            }
            roles_inserted += landed_roles.len();
            if node_new || !landed_roles.is_empty() || disk.is_some() || disks.is_some() {
                let event = crate::port::node_declared_event_with_disk(
                    stamp,
                    n,
                    node_new,
                    &landed_roles,
                    disk.as_ref(),
                    disks.as_ref(),
                )?;
                boss_events::outbox::record_event_in_tx(&mut tx, &event)
                    .await
                    .map_err(JobsError::Storage)?;
            }
        }
        tx.commit().await.map_err(storage)?;
        Ok(crate::port::EstateBatchOutcome {
            received: declared.len(),
            inserted,
            updated,
            roles_inserted,
        })
    }

    async fn recent_events_by_kind(
        &self,
        kind: &str,
        window: &crate::port::EventWindow,
        limit: i64,
    ) -> Result<crate::port::EventPage, JobsError> {
        // The SQL lives in boss-events, which owns audit_log — this
        // crate already writes through its `record_event_in_tx`, and
        // reading through its helper keeps the table's ownership in
        // one place rather than growing a second copy of the query.
        // The whole window travels down WITH the limit rather than
        // being applied to the page that comes back: filtering here
        // would leave a slow series, or an old window, exactly as
        // unreadable as it was before.
        let page = boss_events::tail_http::recent_by_kind(
            &self.pool,
            kind,
            &boss_events::tail_http::KindWindow {
                scope: window.scope.as_deref(),
                host: window.host.as_deref(),
                since: window.since,
                until: window.until,
                latest_per: window.latest_per.as_deref(),
            },
            limit,
        )
        .await
        .map_err(JobsError::Storage)?;
        let rows = page
            .rows
            .into_iter()
            .map(|r| serde_json::to_value(r).map_err(|e| JobsError::Storage(e.to_string())))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(crate::port::EventPage {
            rows,
            total: page.total,
        })
    }

    async fn step_flow_cube(
        &self,
        since: DateTime<Utc>,
    ) -> Result<Vec<crate::station_flow::FlowCell>, JobsError> {
        // Same ownership rule as `recent_events_by_kind`: the SQL
        // against `audit_log` lives in boss-events. What comes back is
        // the log's own row shape; the mapping into the station-facing
        // cell happens here, at the adapter boundary.
        let rows = boss_events::tail_http::step_flow_cube(&self.pool, since)
            .await
            .map_err(JobsError::Storage)?;
        Ok(flow_cells(rows))
    }

    async fn scope_census(
        &self,
        scope: &JobScope,
        limit: i64,
    ) -> Result<Option<std::collections::BTreeSet<String>>, JobsError> {
        // The same scope predicate list_jobs spells in SQL, and
        // JobScope::admits in memory. LIMIT bound+1, so a set past the
        // bound is refused rather than truncated (review 94784c1a, F1).
        let (owner, owners, accounts): (Option<&str>, Option<Vec<String>>, Option<Vec<String>>) =
            match scope {
                JobScope::All => return Ok(None),
                JobScope::None => {
                    return Err(JobsError::Storage("invalid scope census scope".into()));
                }
                JobScope::OwnerIs(id) => (Some(id.as_str()), None, None),
                JobScope::OwnerIn(ids) => (None, Some(ids.clone()), None),
                JobScope::AccountIn(ids) => (None, None, Some(ids.clone())),
            };
        if !(1..=1_000_000).contains(&limit) {
            return Err(JobsError::Storage("invalid scope census bound".into()));
        }
        // `All` returned above, so exactly one bind is non-NULL and the
        // shared AND-of-NULLables clause is this scope's predicate.
        let ids: Vec<String> = sqlx::query_scalar(&format!(
            "SELECT id::text FROM jobs WHERE {} ORDER BY id LIMIT $4",
            job_scope_sql("", 1)
        ))
        .bind(owner)
        .bind(owners)
        .bind(accounts)
        .bind(limit + 1)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        if ids.len() as i64 > limit {
            return Err(JobsError::Storage(
                "the scope's packet census exceeds its bound".into(),
            ));
        }
        Ok(Some(ids.into_iter().collect()))
    }

    async fn events_for_job(
        &self,
        job_id: &JobId,
        limit: i64,
    ) -> Result<Vec<boss_core::event::Event>, JobsError> {
        // Same ownership rule as `recent_events_by_kind`: the SQL
        // against `audit_log` lives in boss-events. Rows come back
        // oldest first, already the newest `limit` of the job's slice.
        let rows = boss_events::tail_http::recent_for_job(&self.pool, &job_id.to_string(), limit)
            .await
            .map_err(JobsError::Storage)?;
        Ok(rows
            .into_iter()
            .map(|r| boss_core::event::Event {
                id: r.event_id,
                timestamp: r.timestamp,
                source: r.source,
                kind: r.kind,
                payload: r.payload,
            })
            .collect())
    }

    async fn drained_events_for_job(
        &self,
        judged: &Job,
        limit: i64,
    ) -> Result<Option<Vec<boss_core::event::Event>>, JobsError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
        let budget = boss_events::statement_budget::StatementBudget::until(
            tokio::time::Instant::now() + std::time::Duration::from_secs(3),
        );
        budget.refresh(&mut tx).await.map_err(JobsError::Storage)?;
        let current = get_job_on(&mut *tx, &judged.id).await?;
        if current
            .as_ref()
            .is_none_or(|job| job.status != judged.status || job.metadata != judged.metadata)
        {
            return Ok(None);
        }
        let id = judged.id.to_string();
        budget.refresh(&mut tx).await.map_err(JobsError::Storage)?;
        if boss_events::outbox::packet_or_step_undrained(&mut *tx, &id)
            .await
            .map_err(JobsError::Storage)?
        {
            return Ok(None);
        }
        budget.refresh(&mut tx).await.map_err(JobsError::Storage)?;
        let rows = boss_events::tail_http::recent_for_job(&mut *tx, &id, limit)
            .await
            .map_err(JobsError::Storage)?;
        tx.rollback()
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
        Ok(Some(
            rows.into_iter()
                .map(|row| boss_core::event::Event {
                    id: row.event_id,
                    timestamp: row.timestamp,
                    source: row.source,
                    kind: row.kind,
                    payload: row.payload,
                })
                .collect(),
        ))
    }

    async fn count_builder_history(
        &self,
        kind: &str,
        run: &JobId,
        partition: boss_core::partition::Partition,
        deadline: tokio::time::Instant,
    ) -> Result<i64, JobsError> {
        boss_events::tail_http::count_jobs_in_builder_history(
            &self.pool, kind, run, partition, deadline,
        )
        .await
        .map_err(JobsError::Storage)?
        .ok_or_else(|| JobsError::Storage("builder history coverage unavailable".into()))
    }

    async fn closure_history(
        &self,
        run: &JobId,
        deadline: tokio::time::Instant,
    ) -> Result<Option<crate::agent_runs::closure::ClosureHistory>, JobsError> {
        use crate::agent_runs::closure::{
            ClosureHistory, MAX_TRANSITIONS, STATE_KINDS, Transition,
        };

        // REPEATABLE READ: the row, the log and the outbox as of one
        // instant, so a close or a reopening that commits during this read
        // is wholly in it or wholly absent.
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        let budget = boss_events::statement_budget::StatementBudget::until(deadline);
        budget.refresh(&mut tx).await.map_err(JobsError::Storage)?;
        let Some(job) = get_job_on(&mut *tx, run).await? else {
            return Ok(None);
        };
        let id = run.to_string();
        let log = boss_events::tail_http::status_history(
            &mut tx,
            &id,
            crate::events::JOB_STATUS_CHANGED,
            &STATE_KINDS,
            // One more than is judged, so a longer history shows itself.
            MAX_TRANSITIONS as i64 + 1,
        )
        .await
        .map_err(JobsError::Storage)?;
        budget.refresh(&mut tx).await.map_err(JobsError::Storage)?;
        let unrecorded = boss_events::outbox::packet_undrained(&mut *tx, &id)
            .await
            .map_err(JobsError::Storage)?;
        tx.rollback()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok(Some(ClosureHistory {
            run: job,
            transitions: log
                .transitions
                .into_iter()
                .map(|row| Transition {
                    event_id: row.event_id,
                    at: row.timestamp,
                    source: row.source,
                    from: row.old_status,
                    to: row.new_status,
                })
                .collect(),
            newest_state: log.newest_state.map(|row| (row.kind, row.payload)),
            state_disagrees_since: log.state_disagrees_since,
            unrecorded,
        }))
    }

    async fn recorded_event(
        &self,
        id: uuid::Uuid,
    ) -> Result<Option<boss_core::event::Event>, JobsError> {
        Ok(boss_events::tail_http::recorded_event(&self.pool, id)
            .await
            .map_err(JobsError::Storage)?
            .map(|row| boss_core::event::Event {
                id: row.event_id,
                timestamp: row.timestamp,
                source: row.source,
                kind: row.kind,
                payload: row.payload,
            }))
    }

    async fn repin_workflow_version_at(
        &self,
        id: &JobId,
        to_version: i32,
        plan: &crate::repin::RepinPlan,
        record: &serde_json::Value,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<Job, JobsError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        // The one column update_job deliberately cannot reach, in its
        // own statement, so re-pinning is always an explicit act — and
        // the record of the move appended in the same statement, with
        // the fold `repin::appended` states in Rust (a non-object
        // metadata or a non-list under the key reads as empty).
        let row = sqlx::query_as::<_, JobRow>(
            r#"
            UPDATE jobs SET
                workflow_version = $2,
                metadata = (CASE WHEN jsonb_typeof(metadata) = 'object'
                                 THEN metadata ELSE '{}'::jsonb END)
                           || jsonb_build_object(
                                'repins',
                                (CASE WHEN jsonb_typeof(metadata -> 'repins') = 'array'
                                      THEN metadata -> 'repins' ELSE '[]'::jsonb END)
                                || jsonb_build_array($4::jsonb)),
                updated_at = $3
            WHERE id = $1
              AND (NOT $5 OR status NOT IN ('closed', 'cancelled'))
            RETURNING id, kind, workflow_version, subject_kind, subject_id, title, owner_id,
                      status, priority_number AS priority, opened_on, opened_at, due_on, closed_on, metadata, tags, partition
            "#,
        )
        .bind(*id.inner().as_uuid())
        .bind(to_version)
        .bind(stamp.timestamp)
        .bind(record.clone())
        .bind(plan.opens_rows())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        // No row: there is none, or ($5) the move writes live rows — an
        // un-skipped or inserted step — and the packet finished since it
        // was judged, so nothing is written (review of 28f3f28a, backlog
        // 4c6b4b74). Read which, in the same transaction, so the refusal
        // names the stored status.
        let Some(row) = row else {
            let stored: Option<String> =
                sqlx::query_scalar("SELECT status FROM jobs WHERE id = $1")
                    .bind(*id.inner().as_uuid())
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(|e| JobsError::Storage(e.to_string()))?;
            return Err(match stored {
                Some(status) => JobsError::TerminalJob { id: *id, status },
                None => JobsError::NotFound(*id),
            });
        };
        let job = row_to_job(row);
        let mut events = vec![stamp.event(
            crate::events::JOB_UPDATED,
            serde_json::to_value(&job).unwrap_or_default(),
        )];

        // The job UPDATE above has already reserved jobs' write mode.
        // Keep native selection's jobs-then-steps order before any step
        // row lock, the version compare's included.
        reserve_step_write(&mut tx).await?;
        // ONLY THE ROWS THE MOVE WAS JUDGED ON ([`RepinPlan::stands`]
        // says why each kind is held). Read AFTER the UPDATE above: an
        // admission takes the packet's row first, as that has, so none lands
        // between this read and the commit. And under each row's own lock,
        // in id order as `all_steps_locked` takes them: a metadata write
        // holds its step and not the packet. Returning drops `tx`, so the
        // UPDATE rolls back with a refusal.
        let standing: Vec<(i32, uuid::Uuid, i64)> = sqlx::query_as(
            "SELECT sort_order, id, xmin::text::bigint FROM steps WHERE job_id = $1 \
             ORDER BY id FOR UPDATE",
        )
        .bind(*id.inner().as_uuid())
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        let standing: Vec<_> = standing
            .into_iter()
            .map(|(place, step, at)| (place, StepId::from_uuid(step), StepVersion::new(at)))
            .collect();
        plan.stands(&standing)?;
        // Each re-projected row. The same freeze `update_step_at`
        // states: a row that is completed or skipped by the time this
        // runs keeps every column the spec projects — it ran under that
        // text — and only its place in the list moves. RETURNING is the
        // row as this statement left it, which is what its state event
        // must carry.
        for r in &plan.reprojected {
            let s = &r.step;
            // The re-projection moves an open step's text, so it moves
            // its shape; the stamps it leaves behind die as at any edit
            // (design 87329a13), or a move to another version and back
            // would revive them. A terminal row keeps its text under the
            // CASEs below, so its shape does not move and nothing dies.
            let shape_before = shape_under_lock(&mut tx, &s.id).await?;
            let current: Option<(String, serde_json::Value)> =
                sqlx::query_as("SELECT status, metadata FROM steps WHERE id = $1")
                    .bind(*s.id.inner().as_uuid())
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(|e| JobsError::Storage(e.to_string()))?;
            if let Some((status, metadata)) = current.as_ref()
                && status != "completed"
                && (status != "skipped" || r.unskipped)
            {
                crate::qualified_slice::preserve_qualification(metadata, &s.metadata)?;
                preserve_first_records(&mut tx, &s.id, &s.metadata).await?;
            }
            // A skipped row the plan re-derived as live ($12, backlog
            // 4c6b4b74) is the one terminal row this writes: pending,
            // with the target's text. Every CASE reads the row as it
            // stood before this statement, so they agree on which rows
            // are frozen.
            let row = sqlx::query_as::<_, StepRow>(
                r#"
                UPDATE steps SET
                    sort_order = $2,
                    status = CASE WHEN status = 'skipped' AND $12 THEN 'pending' ELSE status END,
                    kind = CASE WHEN status = 'completed' OR (status = 'skipped' AND NOT $12)
                                THEN kind ELSE $3 END,
                    title = CASE WHEN status = 'completed' OR (status = 'skipped' AND NOT $12)
                                 THEN title ELSE $4 END,
                    assignee_id = CASE WHEN status = 'completed' OR (status = 'skipped' AND NOT $12)
                                       THEN assignee_id ELSE $5 END,
                    blocked_by = CASE WHEN status = 'completed' OR (status = 'skipped' AND NOT $12)
                                      THEN blocked_by ELSE $6 END,
                    metadata = CASE WHEN status = 'completed' OR (status = 'skipped' AND NOT $12)
                                    THEN metadata ELSE $7 END,
                    fields = CASE WHEN status = 'completed' OR (status = 'skipped' AND NOT $12)
                                  THEN fields ELSE $8 END,
                    sign_offs_required = CASE WHEN status = 'completed'
                                                   OR (status = 'skipped' AND NOT $12)
                                              THEN sign_offs_required ELSE $9 END,
                    assurance_required = CASE WHEN status = 'completed'
                                                   OR (status = 'skipped' AND NOT $12)
                                              THEN assurance_required ELSE $10 END,
                    updated_at = $11
                WHERE id = $1
                RETURNING id, job_id, kind, title, spec_slug, assignee_id, status, sort_order,
                          blocked_by, sign_offs_required, assurance_required, sign_offs, fields,
                          completed_on, metadata, notes, step_plugin_version, embedded_job,
                          completed_by, completed_at
                "#,
            )
            .bind(*s.id.inner().as_uuid())
            .bind(s.sort_order)
            .bind(&s.kind)
            .bind(&s.title)
            .bind(&s.assignee_id)
            .bind(blocked_by_uuids(&s.blocked_by))
            .bind(&s.metadata)
            .bind(serde_json::to_value(&s.fields).unwrap_or_default())
            .bind(serde_json::to_value(&s.sign_offs_required).unwrap_or_default())
            .bind(
                s.assurance_required
                    .and_then(|a| serde_json::to_value(a).ok())
                    .and_then(|v| v.as_str().map(str::to_string)),
            )
            .bind(stamp.timestamp)
            .bind(r.unskipped)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
            let Some(row) = row else {
                return Err(JobsError::StepNotFound(s.id));
            };
            let mut written = row_to_step(row)?;
            let invalidated = match &shape_before {
                Some(before) => crate::events::void_stamps_if_moved(stamp, before, &mut written),
                None => None,
            };
            if invalidated.is_some() {
                write_sign_offs(&mut tx, &written).await?;
            }
            events.push(stamp.event(
                crate::events::STEP_UPDATED,
                crate::events::step_state_payload(&written),
            ));
            events.extend(invalidated);
        }

        // Each inserted row is stamped with its plugin version HERE, in
        // the move's transaction, and its STEP_CREATED is built from the
        // stamped step — the event carries what the row stores, so a
        // replay rebuilds it (backlog aba364fe). The insert's own stamp
        // then keeps the non-zero value it is handed.
        for s in &plan.inserted {
            let mut s = s.clone();
            if s.step_plugin_version == 0 {
                s.step_plugin_version = active_plugin_version(&mut *tx, &s.kind).await?;
            }
            if insert_step_in_tx(&mut tx, &s, stamp.timestamp)
                .await?
                .is_some()
            {
                events.push(stamp.event(
                    crate::events::STEP_CREATED,
                    crate::events::step_state_payload(&s),
                ));
            }
        }
        events.push(stamp.event(
            crate::events::JOB_REPINNED,
            crate::repin::repinned_payload(&id.to_string(), record),
        ));
        for event in &events {
            boss_events::outbox::record_event_in_tx(&mut tx, event)
                .await
                .map_err(JobsError::Storage)?;
        }
        tx.commit()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok(job)
    }

    async fn list_jobs(
        &self,
        filter: &JobFilter,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<Job>, i64), JobsError> {
        self.list_jobs_keeping(filter, None, limit, offset).await
    }

    async fn list_jobs_keeping(
        &self,
        filter: &JobFilter,
        keys: Option<&[&str]>,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<Job>, i64), JobsError> {
        validate_job_list_request(filter, limit, offset)?;
        // Short-circuit when policy says "caller sees nothing" — no
        // point taking a DB round-trip.
        if matches!(filter.scope, JobScope::None) {
            return Ok((Vec::new(), 0));
        }

        // Static query with NULL-OR predicates — sidesteps dynamic
        // query construction. `$4` is the kind_prefix pattern, escaped
        // and given its trailing % (`kind_prefix_pattern`); NULL when
        // no prefix.
        // Policy-scope binds ($7..$9) default to NULL / empty arrays
        // when scope is `All`, which the NULL-OR guards short-circuit.
        let prefix_pattern = filter.kind_prefix.as_deref().map(kind_prefix_pattern);
        let (priority_floor, priority_ceiling) = filter
            .priority_range
            .as_ref()
            .map(priority_range_bounds)
            .unzip();
        // The department filter is two binds: its code and its
        // declaring kinds, both NULL when no department was asked for.
        let department_code = filter.department.as_ref().map(|d| d.code.as_str());
        let department_kinds = filter
            .department
            .as_ref()
            .map(|d| d.declaring_kinds.as_slice());
        let answering_item = filter.answering_item.map(|item| item.to_string());
        // The yard reads this filter on every held-run page. Generic plans
        // cannot infer the partial index predicate from the optional binds.
        // Repeat these two selected conditions as literals for both the page
        // and its count (aad6c5db). The bind's own question is then
        // answered, and `key_stated` spares a generic plan from unpacking
        // every row to ask it again.
        // The rules page reads every dead-lettered packet the same way,
        // and the flags read every flagged one.
        let (held_gate_runs, key_stated) =
            match (filter.kind.as_deref(), filter.metadata_has.as_deref()) {
                (Some("gate-run"), Some("hold")) => {
                    ("kind = 'gate-run' AND metadata ? 'hold'", "TRUE")
                }
                (_, Some("dead_letter")) => ("metadata ? 'dead_letter'", "TRUE"),
                (_, Some("flags")) => ("metadata ? 'flags'", "TRUE"),
                _ => ("TRUE", "FALSE"),
            };
        let narrowed = filter.unawaited_gate_runs.is_some();

        // Translate the scope into three mutually-exclusive parameter
        // sets. Exactly one of scope_owner / scope_owners /
        // scope_accounts is non-NULL for a scoped call; all three
        // are NULL for `All`.
        let (scope_owner, scope_owners, scope_accounts): (
            Option<&str>,
            Option<Vec<String>>,
            Option<Vec<String>>,
        ) = match &filter.scope {
            JobScope::All => (None, None, None),
            JobScope::None => unreachable!("short-circuited above"),
            JobScope::OwnerIs(u) => (Some(u.as_str()), None, None),
            JobScope::OwnerIn(us) => (None, Some(us.clone()), None),
            JobScope::AccountIn(ps) => (None, None, Some(ps.clone())),
        };

        // Ready-step batches and whole review histories need a count
        // and page from one snapshot, even if a write lands between reads.
        let mut snapshot = if filter.unassigned_ready_step.is_some()
            || filter.review_car.is_some()
            || answering_item.is_some()
        {
            Some(
                self.pool
                    .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
                    .await
                    .map_err(|e| JobsError::Storage(e.to_string()))?,
            )
        } else {
            None
        };
        let (from, unawaited_gate_runs) = unawaited_gate_runs_sql(narrowed, 30);
        // $10 is the caller-supplied subject_id filter (asset_id
        // or account_id from the HTTP layer). Before this bind
        // existed, the SQL ignored `filter.subject_id` entirely
        // and returned the full policy-scoped set — which is why
        // /api/jobs?account_id=foo looked empty on every detail page.
        let list_sql = format!(
            r#"
            SELECT id, kind, workflow_version, subject_kind, subject_id, title, owner_id, status,
                   priority_number AS priority, opened_on, opened_at, due_on, closed_on, metadata,
                   tags, partition
            FROM {from}
            WHERE ($1::text IS NULL OR kind = $1)
              AND {held_gate_runs}
              -- $13 is the terminal retention window. With it, $2 is
              -- no longer a plain equality: a board wants live packets
              -- OR recently-closed ones, which is an OR across two
              -- different columns and cannot be expressed by status
              -- alone.
              AND (
                CASE WHEN $13::date IS NULL
                     THEN ($2::text IS NULL OR status = $2)
                     ELSE (status NOT IN ('closed', 'cancelled')
                           OR closed_on >= $13::date)
                END
              )
              AND ($3::text IS NULL OR owner_id = $3)
              AND ($4::text IS NULL OR kind LIKE $4)
              AND {scope}
              AND ($10::text IS NULL OR subject_id = $10)
              -- $11 is the BLOCKER's full id: a waiter matches on the
              -- full id or a >= 8-char prefix of it, mirroring
              -- job_edge_resolves so every accepted wait is findable.
              AND (
                $11::text IS NULL
                OR metadata->>'waiting_on' = $11
                OR (length(metadata->>'waiting_on') >= 8
                    AND $11 LIKE (metadata->>'waiting_on') || '%')
              )
              -- $12 is a JSONB containment document (a station
              -- predicate's bound `metadata_equals`): every key/value
              -- in it must be present on the packet.
              AND ($12::jsonb IS NULL OR metadata @> $12::jsonb)
              -- $15 is a top-level key the packet must carry, whatever
              -- its value (JSONB existence). A probe's usual question
              -- — "the alerts carrying estate_finding" — answered in
              -- the query instead of over a page that may be smaller
              -- than the world (4d9aa761).
              AND ($15::text IS NULL OR {key_stated} OR metadata ? $15::text)
              -- $14 keeps one partition (real / simulated / shadow).
              -- Pushed into SQL, not applied to the page: 87% of
              -- packets are simulated, so a post-fetch filter returns
              -- a nearly empty page and a wrong total.
              AND ($14::text IS NULL OR partition = $14)
              -- $16 is a SET of kinds (the department listing resolves
              -- a department to the kinds whose workflow declares it).
              -- An empty array is a real bind, not NULL, so a
              -- department nobody declares answers zero packets
              -- instead of every packet (cc76f755).
              AND ($16::text[] IS NULL OR kind = ANY($16))
              -- $17 is a department code and $18 the kinds whose
              -- workflow declares it (DepartmentFilter::keeps): a
              -- packet naming a department (a non-empty string, the
              -- rule of department::carried) is in THAT one; a packet
              -- naming none is in its kind's. Retros and page-audits
              -- name theirs and their kinds declare none (481d7939).
              AND (
                $17::text IS NULL
                OR CASE WHEN jsonb_typeof(metadata->'department') = 'string'
                             AND metadata->>'department' <> ''
                        THEN metadata->>'department' = $17
                        ELSE kind = ANY($18::text[])
                   END
              )
              -- $19 is one priority. The port carried the field and the
              -- in-memory adapter honoured it while this query bound
              -- nothing for it, so an `urgent` listing answered every
              -- packet (backlog 74569e94: the top board's outranks read
              -- was its first caller).
              AND ($19::smallint IS NULL OR priority_number = $19)
              -- $20 is live (false) or terminal (true), ANDed with the
              -- window above: `terminal = true` plus $13 is the
              -- window's departures alone (backlog a22311a1).
              AND ($20::bool IS NULL
                   OR (status IN ('closed', 'cancelled')) = $20)
              AND ($21::text[] IS NULL OR NOT (kind = ANY($21)))
              AND ($23::timestamptz IS NULL OR EXISTS (
                SELECT 1 FROM steps s
                WHERE s.job_id = jobs.id AND s.completed_at >= $23
              ))
              AND ($24::text IS NULL OR EXISTS (
                SELECT 1 FROM steps s
                WHERE s.job_id = jobs.id AND s.spec_slug = $24
                  AND s.status = 'ready' AND s.assignee_id IS NULL
              ))
              AND ($25::text IS NULL OR (
                kind = 'backlog-item'
                AND COALESCE(NULLIF(CASE WHEN jsonb_typeof(metadata->'company_outcome') = 'string'
                                        THEN metadata->>'company_outcome' END, ''), 'upkeep') = $25
              ))
              AND {review_car}
              -- $27..$28 is an inclusive range over the priority
              -- NUMBER, a band's floor..=ceiling: the top board's
              -- outranks read asked for each legacy word by $19 and
              -- never fetched a 750 (backlog 9ca42fe5).
              AND ($27::smallint IS NULL
                   OR priority_number BETWEEN $27 AND $28::smallint)
              AND {answering_item}
              AND {unawaited_gate_runs}
              -- opened_on is a DATE: a busy day is one big tie, and a
              -- LIMIT over an arbitrary order returns an arbitrary
              -- subset (2026-09-07 held 398 closed pr-trains; the
              -- yard's window of 60 showed the morning and dropped
              -- the evening). Admission instant, then id, makes the
              -- page deterministic. The in-memory adapter sorts the
              -- same way — pinned by tests on both sides.
            ORDER BY CASE WHEN $22::bool THEN COALESCE(opened_at, created_at) END ASC,
                     CASE WHEN NOT $22::bool THEN opened_on END DESC,
                     CASE WHEN NOT $22::bool THEN created_at END DESC,
                     id
            LIMIT $5 OFFSET $6
        "#,
            scope = job_scope_sql("", 7),
            review_car = review_car_sql(26),
            answering_item = answering_item_sql(29),
        );
        // The cut is made outside the page. Inside it, every row OFFSET
        // skips is unpacked and cut too, and then dropped: five pages of
        // 4353 cars took longer than reading them whole.
        let list_sql = match keys {
            Some(_) => format!(
                "SELECT id, kind, workflow_version, subject_kind, subject_id, title, owner_id, \
                 status, priority, opened_on, opened_at, due_on, closed_on, \
                 {kept} AS metadata, tags, partition FROM ({list_sql}) AS page",
                kept = kept_metadata_sql(31),
            ),
            None => list_sql,
        };

        let page = sqlx::query_as::<_, JobRow>(&list_sql)
            .bind(filter.kind.as_deref())
            .bind(filter.status.map(job_status_str))
            .bind(filter.owner_id.as_deref())
            .bind(prefix_pattern.as_deref())
            .bind(limit)
            .bind(offset)
            .bind(scope_owner)
            .bind(scope_owners.as_deref())
            .bind(scope_accounts.as_deref())
            .bind(filter.subject_id.as_deref())
            .bind(filter.waiting_on.as_deref())
            .bind(filter.metadata_contains.as_ref())
            .bind(filter.closed_since)
            .bind(filter.partition.map(Partition::as_str))
            .bind(filter.metadata_has.as_deref())
            .bind(filter.kinds.as_deref())
            .bind(department_code)
            .bind(department_kinds)
            .bind(filter.priority.map(priority_filter))
            .bind(filter.terminal)
            .bind(filter.excluded_kinds.as_deref())
            .bind(filter.oldest_first)
            .bind(filter.step_completed_since)
            .bind(filter.unassigned_ready_step.as_deref())
            .bind(filter.company_outcome.as_deref())
            .bind(filter.review_car.as_deref())
            .bind(priority_floor)
            .bind(priority_ceiling)
            .bind(answering_item.as_deref())
            .bind(filter.unawaited_gate_runs.as_deref());
        let page = match keys {
            Some(keys) => page.bind(keys),
            None => page,
        };
        let rows = match snapshot.as_mut() {
            Some(transaction) => page.fetch_all(&mut **transaction).await,
            None => page.fetch_all(&self.pool).await,
        }
        .map_err(|e| JobsError::Storage(e.to_string()))?;

        let (from, unawaited_gate_runs) = unawaited_gate_runs_sql(narrowed, 27);
        let count_sql = format!(
            r#"
            SELECT COUNT(*) FROM {from}
            WHERE ($1::text IS NULL OR kind = $1)
              AND {held_gate_runs}
              AND (
                CASE WHEN $11::date IS NULL
                     THEN ($2::text IS NULL OR status = $2)
                     ELSE (status NOT IN ('closed', 'cancelled')
                           OR closed_on >= $11::date)
                END
              )
              AND ($3::text IS NULL OR owner_id = $3)
              AND ($4::text IS NULL OR kind LIKE $4)
              AND {scope}
              AND ($8::text IS NULL OR subject_id = $8)
              AND (
                $9::text IS NULL
                OR metadata->>'waiting_on' = $9
                OR (length(metadata->>'waiting_on') >= 8
                    AND $9 LIKE (metadata->>'waiting_on') || '%')
              )
              AND ($10::jsonb IS NULL OR metadata @> $10::jsonb)
              -- Same partition as the list query, so `total` agrees
              -- with the rows actually returned.
              AND ($12::text IS NULL OR partition = $12)
              -- Same key-existence clause as the list query, for the
              -- same reason.
              AND ($13::text IS NULL OR {key_stated} OR metadata ? $13::text)
              -- Same kind-set clause as the list query, for the same
              -- reason.
              AND ($14::text[] IS NULL OR kind = ANY($14))
              -- Same department clause as the list query, for the same
              -- reason.
              AND (
                $15::text IS NULL
                OR CASE WHEN jsonb_typeof(metadata->'department') = 'string'
                             AND metadata->>'department' <> ''
                        THEN metadata->>'department' = $15
                        ELSE kind = ANY($16::text[])
                   END
              )
              -- Same priority clause as the list query, for the same
              -- reason.
              AND ($17::smallint IS NULL OR priority_number = $17)
              -- Same live-or-terminal clause as the list query, for
              -- the same reason.
              AND ($18::bool IS NULL
                   OR (status IN ('closed', 'cancelled')) = $18)
              AND ($19::text[] IS NULL OR NOT (kind = ANY($19)))
              AND ($20::timestamptz IS NULL OR EXISTS (
                SELECT 1 FROM steps s
                WHERE s.job_id = jobs.id AND s.completed_at >= $20
              ))
              AND ($21::text IS NULL OR EXISTS (
                SELECT 1 FROM steps s
                WHERE s.job_id = jobs.id AND s.spec_slug = $21
                  AND s.status = 'ready' AND s.assignee_id IS NULL
              ))
              AND ($22::text IS NULL OR (
                kind = 'backlog-item'
                AND COALESCE(NULLIF(CASE WHEN jsonb_typeof(metadata->'company_outcome') = 'string'
                                        THEN metadata->>'company_outcome' END, ''), 'upkeep') = $22
              ))
              AND {review_car}
              -- Same priority range as the list query, for the same
              -- reason.
              AND ($24::smallint IS NULL
                   OR priority_number BETWEEN $24 AND $25::smallint)
              AND {answering_item}
              AND {unawaited_gate_runs}
            "#,
            scope = job_scope_sql("", 5),
            review_car = review_car_sql(23),
            answering_item = answering_item_sql(26),
        );
        let count = sqlx::query_scalar(&count_sql)
            .bind(filter.kind.as_deref())
            .bind(filter.status.map(job_status_str))
            .bind(filter.owner_id.as_deref())
            .bind(prefix_pattern.as_deref())
            .bind(scope_owner)
            .bind(scope_owners.as_deref())
            .bind(scope_accounts.as_deref())
            .bind(filter.subject_id.as_deref())
            .bind(filter.waiting_on.as_deref())
            .bind(filter.metadata_contains.as_ref())
            .bind(filter.closed_since)
            .bind(filter.partition.map(Partition::as_str))
            .bind(filter.metadata_has.as_deref())
            .bind(filter.kinds.as_deref())
            .bind(department_code)
            .bind(department_kinds)
            .bind(filter.priority.map(priority_filter))
            .bind(filter.terminal)
            .bind(filter.excluded_kinds.as_deref())
            .bind(filter.step_completed_since)
            .bind(filter.unassigned_ready_step.as_deref())
            .bind(filter.company_outcome.as_deref())
            .bind(filter.review_car.as_deref())
            .bind(priority_floor)
            .bind(priority_ceiling)
            .bind(answering_item.as_deref())
            .bind(filter.unawaited_gate_runs.as_deref());
        // A page the set ended on has counted it: fewer rows than asked
        // for, from its start or past some. Only the narrowed gate-run
        // list takes that answer. Its count reads every held run again,
        // which was half of what the yard's held read cost (aad6c5db);
        // every other list keeps asking.
        let got = i64::try_from(rows.len()).unwrap_or(i64::MAX);
        let ended = got < limit && (got > 0 || offset == 0);
        let total: i64 = match snapshot.as_mut() {
            _ if narrowed && ended => Ok(offset + got),
            Some(transaction) => count.fetch_one(&mut **transaction).await,
            None => count.fetch_one(&self.pool).await,
        }
        .map_err(|e| JobsError::Storage(e.to_string()))?;

        if let Some(transaction) = snapshot {
            transaction
                .commit()
                .await
                .map_err(|e| JobsError::Storage(e.to_string()))?;
        }

        Ok((rows.into_iter().map(row_to_job).collect(), total))
    }

    async fn add_step_at(
        &self,
        step: &Step,
        now: chrono::DateTime<chrono::Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        let inserted = insert_step_in_tx(&mut tx, step, now).await?;
        // OUTBOX (phase 2): the caller's events (STEP_CREATED) record
        // with the row — only when the INSERT actually inserted (the
        // replay guard doubles as the event gate).
        if inserted.is_some() {
            for event in events {
                boss_events::outbox::record_event_in_tx(&mut tx, event)
                    .await
                    .map_err(JobsError::Storage)?;
            }
        }
        tx.commit()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok(())
    }

    async fn get_step(&self, id: &StepId) -> Result<Option<Step>, JobsError> {
        Ok(self.get_step_versioned(id).await?.map(|(step, _)| step))
    }

    async fn get_step_versioned(
        &self,
        id: &StepId,
    ) -> Result<Option<(Step, StepVersion)>, JobsError> {
        let row = sqlx::query_as::<_, VersionedStepRow>(&format!(
            "{VERSIONED_STEP_SELECT} WHERE id = $1"
        ))
        .bind(*id.inner().as_uuid())
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        row.map(|r| Ok((row_to_step(r.step)?, StepVersion::new(r.row_version))))
            .transpose()
    }

    #[cfg(feature = "test-support")]
    async fn update_step_at(
        &self,
        step: &Step,
        now: chrono::DateTime<chrono::Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        self.write_step(step, None, None, None, now, events).await
    }

    async fn update_step_if_unchanged_at(
        &self,
        step: &Step,
        read: StepVersion,
        now: chrono::DateTime<chrono::Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        self.write_step(step, Some(read), None, None, now, events)
            .await
    }

    async fn retire_changes_alarm_step_at(
        &self,
        step: &Step,
        read: StepVersion,
        guard: &crate::changes_alarm_retirement::Retirement,
        now: chrono::DateTime<chrono::Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        self.write_step(step, Some(read), None, Some(guard), now, events)
            .await
    }

    async fn update_step_while_open_at(
        &self,
        step: &Step,
        read: StepVersion,
        open: &StepId,
        now: chrono::DateTime<chrono::Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        self.write_step(step, Some(read), Some(While::Open(open)), None, now, events)
            .await
    }

    async fn update_step_while_packet_reads_at(
        &self,
        step: &Step,
        read: StepVersion,
        expect: &serde_json::Map<String, serde_json::Value>,
        now: chrono::DateTime<chrono::Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        let held = Some(While::PacketReads(expect));
        self.write_step(step, Some(read), held, None, now, events)
            .await
    }

    async fn complete_step_from_record_at(
        &self,
        step: &Step,
        judged: JudgedOn<'_>,
        now: chrono::DateTime<chrono::Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        let read = judged.steps.get(&step.id).copied();
        let read = read.ok_or(JobsError::StepNotFound(step.id))?;
        self.write_step(
            step,
            Some(read),
            Some(While::Judged(judged)),
            None,
            now,
            events,
        )
        .await
    }

    async fn first_step_record(
        &self,
        id: &StepId,
        key: &str,
    ) -> Result<Option<crate::first_record::FirstRecord>, JobsError> {
        let receipt: Option<String> = sqlx::query_scalar(
            "SELECT receipt FROM step_first_records WHERE step_id = $1 AND key = $2",
        )
        .bind(*id.inner().as_uuid())
        .bind(key)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        receipt
            .map(|raw| {
                serde_json::from_str(&raw)
                    .map_err(|_| JobsError::Storage("invalid first record projection".into()))
            })
            .transpose()
    }

    async fn record_step_metadata_if_unchanged_at(
        &self,
        id: &StepId,
        key: &str,
        value: &serde_json::Value,
        read: Option<StepVersion>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::first_record::FirstRecordResult, JobsError> {
        self.record_step_metadata_guarded_at(id, key, value, read, stamp, None)
            .await
    }
    async fn record_step_metadata_guarded_at(
        &self,
        id: &StepId,
        key: &str,
        value: &serde_json::Value,
        read: Option<StepVersion>,
        stamp: &boss_core::publisher::EventStamp,
        guard: Option<&crate::signer_write::SignerWriteGuard>,
    ) -> Result<crate::first_record::FirstRecordResult, JobsError> {
        use crate::first_record::{FirstRecord, FirstRecordResult};
        if !crate::first_record::valid_key(key) {
            return Err(JobsError::Storage("invalid first record key".into()));
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        if let Some(guard) = guard {
            signer_job_in(&mut tx, guard, stamp).await?;
        }
        reserve_step_write(&mut tx).await?;
        let row = sqlx::query_as::<_, VersionedStepRow>(&format!(
            "{VERSIONED_STEP_SELECT} WHERE id = $1 FOR UPDATE"
        ))
        .bind(*id.inner().as_uuid())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        let Some(row) = row else {
            return Ok(FirstRecordResult::NotFound);
        };
        let row_version = StepVersion::new(row.row_version);
        if let Some(guard) = guard {
            guard.check_row(row_version, id, stamp)?;
        }
        let mut step = row_to_step(row.step)?;
        // A replay still returns protected evidence: do not reuse a stale
        // authorization judgment after declarations move under the row lock.
        if read.is_some_and(|read| read != row_version) {
            return Err(JobsError::StepChanged { id: *id });
        }
        let existing: Option<String> = sqlx::query_scalar(
            "SELECT receipt FROM step_first_records WHERE step_id = $1 AND key = $2",
        )
        .bind(*id.inner().as_uuid())
        .bind(key)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        if let Some(guard) = guard {
            guard.check_before_dispatch(stamp)?;
        }
        if let Some(existing) = existing {
            let record: FirstRecord = serde_json::from_str(&existing)
                .map_err(|_| JobsError::Storage("invalid first record projection".into()))?;
            return Ok(if record.matches(value) {
                FirstRecordResult::Replayed(record)
            } else {
                FirstRecordResult::Conflict {
                    job_id: step.job_id,
                    step_id: *id,
                    key: key.into(),
                }
            });
        }
        if matches!(step.status, StepStatus::Completed | StepStatus::Skipped) {
            return Ok(FirstRecordResult::Terminal);
        }
        if step.metadata.get(key).is_some() {
            return Ok(FirstRecordResult::Conflict {
                job_id: step.job_id,
                step_id: *id,
                key: key.into(),
            });
        }
        let before = step.shape_hash();
        let mut metadata = step.metadata.as_object().cloned().unwrap_or_default();
        metadata.insert(key.into(), value.clone());
        crate::qualified_slice::preserve(
            &step.metadata,
            &serde_json::Value::Object(metadata.clone()),
        )?;
        step.metadata = serde_json::Value::Object(metadata);
        let invalidated = crate::events::void_stamps_if_moved(stamp, &before, &mut step);
        let record = FirstRecord::new(step.job_id, *id, key, value, stamp, uuid::Uuid::new_v4());
        let event = record.event(&step, stamp);
        let state_event = stamp.event(
            crate::events::STEP_UPDATED,
            crate::events::step_state_payload(&step),
        );
        sqlx::query(
            "UPDATE steps SET metadata = $2, sign_offs = $3, updated_at = $4 WHERE id = $1",
        )
        .bind(*id.inner().as_uuid())
        .bind(&step.metadata)
        .bind(serde_json::to_value(&step.sign_offs).map_err(|e| JobsError::Storage(e.to_string()))?)
        .bind(stamp.timestamp)
        .execute(&mut *tx)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        let serialized =
            serde_json::to_string(&record).map_err(|e| JobsError::Storage(e.to_string()))?;
        sqlx::query("INSERT INTO step_first_records (step_id, key, receipt) VALUES ($1,$2,$3)")
            .bind(*id.inner().as_uuid())
            .bind(key)
            .bind(serialized)
            .execute(&mut *tx)
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        boss_events::outbox::record_event_in_tx(&mut tx, &event)
            .await
            .map_err(JobsError::Storage)?;
        boss_events::outbox::record_event_in_tx(&mut tx, &state_event)
            .await
            .map_err(JobsError::Storage)?;
        if let Some(event) = invalidated {
            boss_events::outbox::record_event_in_tx(&mut tx, &event)
                .await
                .map_err(JobsError::Storage)?;
        }
        if let Some(guard) = guard {
            guard.check_before_dispatch(stamp)?;
        }
        tx.commit()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok(FirstRecordResult::Recorded(record))
    }

    /// Locks, in the order the job and step writers take them: the mode a
    /// step write needs, the approval's job and step, the car's job, the
    /// car's review step. All are held to the commit, so an approval
    /// voided or cancelled, or a step written, waits or was already seen.
    async fn correct_release_reservation_at(
        &self,
        ask: &crate::release_reservation::Ask,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::release_reservation::Outcome, JobsError> {
        use crate::first_record::FirstRecord;
        use crate::release_reservation::{Decision, Held, Outcome, decide, stated, written};
        let storage = |e: sqlx::Error| JobsError::Storage(e.to_string());
        let key = crate::car::RELEASER_CORRECTION;
        let id = *ask.step.inner().as_uuid();
        let mut tx = self.pool.begin().await.map_err(storage)?;
        reserve_step_write(&mut tx).await?;
        let Some(approval) = crate::passkey_approval::read_in(&mut tx, ask.approval)
            .await
            .map_err(storage)?
        else {
            return Ok(Outcome::Refused(format!(
                "approval {} names no packet",
                ask.approval
            )));
        };
        let car = sqlx::query_as::<_, JobRow>(&format!("{JOB_BY_ID_QUERY} FOR SHARE"))
            .bind(*ask.car.inner().as_uuid())
            .fetch_optional(&mut *tx)
            .await
            .map_err(storage)?
            .map(row_to_job);
        let row = sqlx::query_as::<_, VersionedStepRow>(&format!(
            "{VERSIONED_STEP_SELECT} WHERE id = $1 FOR UPDATE"
        ))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?;
        let (Some(car), Some(row)) = (car, row) else {
            return Err(JobsError::StepNotFound(ask.step));
        };
        let version = StepVersion::new(row.row_version).scoped_token(&ask.car, &ask.step);
        let step = row_to_step(row.step)?;
        let corrected: Option<FirstRecord> = sqlx::query_scalar::<_, String>(
            "SELECT receipt FROM step_first_records WHERE step_id = $1 AND key = $2",
        )
        .bind(id)
        .bind(key)
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?
        .map(|receipt| serde_json::from_str(&receipt))
        .transpose()
        .map_err(|_| JobsError::Storage("invalid first record projection".into()))?;
        let held = Held {
            car: &car,
            step: &step,
            version: &version,
            corrected: corrected.as_ref(),
        };
        let value = match decide(ask, &approval, &held) {
            Decision::Answer(outcome) => return Ok(*outcome),
            Decision::Write(value) => value,
        };
        let mut after = written(&step, &value);
        preserve_first_records(&mut tx, &ask.step, &after.metadata).await?;
        let record = FirstRecord::new(car.id, ask.step, key, &value, stamp, uuid::Uuid::new_v4());
        let events = stated(&step, &mut after, &record, stamp)?;
        let receipt =
            serde_json::to_string(&record).map_err(|e| JobsError::Storage(e.to_string()))?;
        sqlx::query(
            "UPDATE steps SET metadata = $2, sign_offs = $3, updated_at = $4 WHERE id = $1",
        )
        .bind(id)
        .bind(&after.metadata)
        .bind(
            serde_json::to_value(&after.sign_offs)
                .map_err(|e| JobsError::Storage(e.to_string()))?,
        )
        .bind(stamp.timestamp)
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
        sqlx::query("INSERT INTO step_first_records (step_id, key, receipt) VALUES ($1,$2,$3)")
            .bind(id)
            .bind(key)
            .bind(receipt)
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        for event in &events {
            boss_events::outbox::record_event_in_tx(&mut tx, event)
                .await
                .map_err(JobsError::Storage)?;
        }
        tx.commit().await.map_err(storage)?;
        Ok(Outcome::Corrected(record))
    }

    async fn merge_step_metadata_at(
        &self,
        id: &StepId,
        patch: &serde_json::Map<String, serde_json::Value>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<Step, JobsError> {
        self.merge_step_metadata_guarded_at(id, patch, stamp, None, None)
            .await
    }
    async fn merge_step_metadata_guarded_at(
        &self,
        id: &StepId,
        patch: &serde_json::Map<String, serde_json::Value>,
        stamp: &boss_core::publisher::EventStamp,
        guard: Option<&crate::signer_write::SignerWriteGuard>,
        expect: Option<&serde_json::Map<String, serde_json::Value>>,
    ) -> Result<Step, JobsError> {
        self.merge_step_metadata_checked_at(id, patch, stamp, guard, expect, None)
            .await
    }
    async fn merge_step_metadata_checked_at(
        &self,
        id: &StepId,
        patch: &serde_json::Map<String, serde_json::Value>,
        stamp: &boss_core::publisher::EventStamp,
        guard: Option<&crate::signer_write::SignerWriteGuard>,
        expect: Option<&serde_json::Map<String, serde_json::Value>>,
        read: Option<StepVersion>,
    ) -> Result<Step, JobsError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        if let Some(guard) = guard {
            signer_job_in(&mut tx, guard, stamp).await?;
        }
        // The shape the stamps were attesting, under the lock the merge
        // below then writes through (design 87329a13). A missing row
        // reads None here and is named by the disambiguation below.
        let shape_before = shape_under_lock(&mut tx, id).await?;
        if let Some(read) = read {
            let current: Option<i64> =
                sqlx::query_scalar("SELECT xmin::text::bigint FROM steps WHERE id=$1")
                    .bind(*id.inner().as_uuid())
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(|e| JobsError::Storage(e.to_string()))?;
            let current = StepVersion::new(current.ok_or(JobsError::StepNotFound(*id))?);
            if current != read {
                return Err(JobsError::StepChanged { id: *id });
            }
        }
        if let Some(guard) = guard {
            let version: Option<i64> =
                sqlx::query_scalar("SELECT xmin::text::bigint FROM steps WHERE id=$1")
                    .bind(*id.inner().as_uuid())
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(|e| JobsError::Storage(e.to_string()))?;
            guard.check_row(
                StepVersion::new(version.ok_or(JobsError::StepNotFound(*id))?),
                id,
                stamp,
            )?;
        }
        let metadata: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT metadata FROM steps WHERE id = $1")
                .bind(*id.inner().as_uuid())
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| JobsError::Storage(e.to_string()))?;
        // The caller's precondition, judged on the row `shape_under_lock`
        // locked FOR UPDATE above, so no writer lands between this read
        // and the UPDATE below (review 792b871a N1).
        if let (Some(expect), Some(stored)) = (expect, metadata.as_ref())
            && !crate::step_metadata_write::metadata_still_reads(stored, expect)
        {
            return Err(JobsError::StepChanged { id: *id });
        }
        // The station request goes with the run edge, judged on the row
        // the lock above holds (design 928cb553 D1). A missing row is
        // named by the disambiguation below.
        let stored = metadata.as_ref().unwrap_or(&serde_json::Value::Null);
        // A tie over a run is the claim's own only by the claim's original,
        // read in this transaction (review 1ab829a7 F1).
        let original =
            match crate::agent_runs::claim_request::original_to_judge(stored, patch, expect) {
                Some(request) => station_claim_receipt_on(&mut *tx, request).await?,
                None => None,
            };
        let patch = &crate::agent_runs::claim_request::merge_patch(
            stored,
            patch,
            expect,
            original.as_deref(),
        );
        // Same split as merge_job_metadata_at: null values are
        // removals, everything else upserts. Top-level only.
        let removals: Vec<String> = patch
            .iter()
            .filter(|(_, v)| v.is_null())
            .map(|(k, _)| k.clone())
            .collect();
        let upserts: serde_json::Map<String, serde_json::Value> = patch
            .iter()
            .filter(|(_, v)| !v.is_null())
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if let Some(metadata) = &metadata {
            let mut proposed = metadata.as_object().cloned().unwrap_or_default();
            for (key, value) in patch {
                if value.is_null() {
                    proposed.remove(key);
                } else {
                    proposed.insert(key.clone(), value.clone());
                }
            }
            let proposed = serde_json::Value::Object(proposed);
            crate::flow_resources::preserve_token(metadata, &proposed)?;
            crate::qualified_slice::preserve(metadata, &proposed)?;
            preserve_first_records(&mut tx, id, &proposed).await?;
        }
        // ONE statement is the atomicity, and the terminal freeze
        // rides its WHERE clause: a step that completed between the
        // caller's read and this write matches no row, instead of
        // being silently frozen by a CASE the way `update_step_at`'s
        // full-row re-sends are. The 0-row case is disambiguated
        // below inside the same transaction.
        let row = sqlx::query_as::<_, StepRow>(
            r#"
            UPDATE steps SET
                metadata = (CASE WHEN jsonb_typeof(metadata) = 'object'
                                 THEN metadata ELSE '{}'::jsonb END
                            || $2::jsonb) - $3::text[],
                updated_at = $4
            WHERE id = $1 AND status NOT IN ('completed', 'skipped')
            RETURNING id, job_id, kind, title, spec_slug, assignee_id, status, sort_order,
                      blocked_by, sign_offs_required, assurance_required, sign_offs, fields,
                      completed_on, metadata, notes, step_plugin_version, embedded_job,
                      completed_by, completed_at
            "#,
        )
        .bind(*id.inner().as_uuid())
        .bind(serde_json::Value::Object(upserts))
        .bind(&removals)
        .bind(stamp.timestamp)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        let Some(row) = row else {
            // Missing, or terminal? The refusal must say which — a
            // false "not found" for a frozen row is the confident
            // wrong answer this crate keeps relearning to avoid.
            let status: Option<String> =
                sqlx::query_scalar("SELECT status FROM steps WHERE id = $1")
                    .bind(*id.inner().as_uuid())
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(|e| JobsError::Storage(e.to_string()))?;
            return Err(match status {
                Some(status) => JobsError::TerminalStep { id: *id, status },
                None => JobsError::StepNotFound(*id),
            });
        };
        let mut step = row_to_step(row)?;
        // A STAMP DIES WHEN THE SHAPE IT SIGNED LEAVES THE STEP (design
        // 87329a13, backlog c085256d). A merge that moved the shape
        // voids every live stamp on the row here, in this transaction,
        // and the invalidation event listing them records beside the
        // STEP_UPDATED — the void is part of the edit, not a note about
        // it that a failed second write could lose.
        let invalidated = match &shape_before {
            Some(before) => crate::events::void_stamps_if_moved(stamp, before, &mut step),
            None => None,
        };
        if invalidated.is_some() {
            write_sign_offs(&mut tx, &step).await?;
        }
        // OUTBOX (phase 2): the STEP_UPDATED state event is built from
        // the POST-merge row this transaction just produced and
        // records with it — same rule as the job merge, and the same
        // packet budget, judged against the metadata found under the
        // lock (backlog 4f8783fb).
        let event = stamp.event(
            crate::events::STEP_UPDATED,
            crate::events::step_state_payload(&step),
        );
        crate::packet_budget::admit_against(
            &event,
            metadata.as_ref().unwrap_or(&serde_json::Value::Null),
        )
        .map_err(JobsError::OverBudget)?;
        boss_events::outbox::record_event_in_tx(&mut tx, &event)
            .await
            .map_err(JobsError::Storage)?;
        if let Some(event) = &invalidated {
            boss_events::outbox::record_event_in_tx(&mut tx, event)
                .await
                .map_err(JobsError::Storage)?;
        }
        if let Some(guard) = guard {
            guard.check_before_dispatch(stamp)?;
        }
        tx.commit()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok(step)
    }

    async fn station_claim_receipt(
        &self,
        request_id: uuid::Uuid,
    ) -> Result<Option<crate::station_claim::SelectionReceipt>, JobsError> {
        station_claim_receipt_on(&self.pool, request_id).await
    }

    async fn record_empty_pull(
        &self,
        ingress: Option<&crate::station_claim::AuthenticatedSelectionIngress>,
        request_id: uuid::Uuid,
        receipt: crate::station_claim::SelectionReceipt,
        event: boss_core::event::Event,
    ) -> Result<crate::station_claim::EmptyPullWrite, JobsError> {
        use crate::station_claim::EmptyPullWrite;

        let deadline = ingress.map(crate::native_selection_store::SelectionDeadline::from_ingress);
        let budget = deadline.map(|deadline| deadline.sql_budget());
        // Every native claim holds station_claim_receipts under its locks,
        // so this write waits behind each one in flight. It spends the
        // pull's own budget doing so, as the claim does, and COMMIT is
        // dispatched outside that budget (review 0f96725c F4).
        let write = async {
            let mut tx = self
                .pool
                .begin()
                .await
                .map_err(|error| JobsError::Storage(error.to_string()))?;
            boss_events::statement_budget::refresh(&mut tx, budget)
                .await
                .map_err(JobsError::Storage)?;
            // The receipt and its fact commit together or not at all, as a
            // claim's do. An original already stored under the request wins:
            // nothing is written, and the caller judges the replay against it.
            let inserted = sqlx::query(
                "INSERT INTO station_claim_receipts (request_id, receipt) VALUES ($1, $2) \
                 ON CONFLICT (request_id) DO NOTHING",
            )
            .bind(request_id)
            .bind(receipt.json())
            .execute(&mut *tx)
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?
            .rows_affected();
            if inserted == 0 {
                return Ok(None);
            }
            boss_events::outbox::record_event_with_budget_in_tx(&mut tx, &event, budget)
                .await
                .map_err(JobsError::Storage)?;
            if budget.is_some() {
                boss_events::statement_budget::release_before_commit(&mut tx)
                    .await
                    .map_err(JobsError::Storage)?;
            }
            Ok(Some(tx))
        };
        let written = match &deadline {
            Some(deadline) => deadline.before_dispatch(write).await?,
            None => write.await?,
        };
        let Some(tx) = written else {
            return station_claim_receipt_on(&self.pool, request_id)
                .await?
                .map(EmptyPullWrite::Replayed)
                .ok_or_else(|| {
                    JobsError::Storage(format!(
                        "request {request_id} had an original when the Empty receipt was \
                         refused, and none when it was read back"
                    ))
                });
        };
        tx.commit()
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
        Ok(EmptyPullWrite::Recorded(receipt))
    }

    fn native_selection_requires_ingress(&self) -> bool {
        self.native_selection.is_some()
    }

    async fn native_selection_read(
        &self,
        ingress: &crate::station_claim::AuthenticatedSelectionIngress,
        request_id: uuid::Uuid,
        station: &str,
    ) -> Result<Option<crate::station_claim::NativeSelectionRead>, JobsError> {
        match &self.native_selection {
            Some(store) => store
                .read_selection(ingress, request_id, station)
                .await
                .map(Some),
            None => Ok(None),
        }
    }

    async fn prepare_native_selection(
        &self,
        ingress: crate::station_claim::AuthenticatedSelectionIngress,
        request_id: uuid::Uuid,
        station: &str,
    ) -> Result<Option<crate::station_claim::NativeAuthorityObservation>, JobsError> {
        match &self.native_selection {
            Some(store) => store
                .observe_authority(ingress, request_id, station)
                .await
                .map(Some),
            None => Ok(None),
        }
    }

    async fn open_packets(
        &self,
        scope: &JobScope,
    ) -> Result<Vec<std::sync::Arc<crate::selection_population::Packet>>, JobsError> {
        self.open.read(&self.pool, scope).await
    }

    async fn prepared_population(
        &self,
        scope: &JobScope,
    ) -> Result<Option<crate::selection_population::PreparedPopulation>, JobsError> {
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
        prepared_population_on(&mut conn, scope).await.map(Some)
    }

    async fn claim_station_head_at(
        &self,
        context: &crate::station_claim::SelectionContext,
        actor: &str,
        displaceable: &[String],
        stamp: &boss_core::publisher::EventStamp,
        events: &[boss_core::event::Event],
    ) -> Result<crate::station_claim::SelectionResult, JobsError> {
        let store = self.native_selection.as_ref().ok_or_else(|| {
            JobsError::SelectionConflict("native selection store is not configured".into())
        })?;
        let observation = context.native_authority.as_ref().ok_or_else(|| {
            JobsError::SelectionConflict("native selection authority owners unavailable".into())
        })?;
        if !store.observes(observation)
            || context.request_id != observation.request_id
            || context.station.name != observation.station_name
            || actor != observation.ingress.actor_id()
            || Some(stamp.actor()) != observation.user.ambient_actor().as_ref()
        {
            return Err(JobsError::SelectionConflict(
                "native selection authority belongs to another constructor".into(),
            ));
        }
        let deadline =
            crate::native_selection_store::SelectionDeadline::from_ingress(&observation.ingress);
        use crate::selection_phases::Phase;
        observation.ingress.enter(Phase::IdentityPolicyRead);
        // Original replay precedes fresh mutation owners, but never current
        // authenticated Read/scope or constructor identity. Direct port callers
        // receive the same owner contract as the HTTP door.
        let read = store
            .read_selection(
                &observation.ingress,
                context.request_id,
                &context.station.name,
            )
            .await?;
        if let Some(original) = read.original {
            return Ok(crate::station_claim::SelectionResult::Replayed(original));
        }
        if read.user != observation.user
            || read.scope != observation.scope
            || context.scope != read.scope
        {
            return Err(JobsError::SelectionConflict(
                "native current read identity or scope changed".into(),
            ));
        }
        observation.ingress.enter(Phase::LockWait);
        let (tx, bay_lock) = match store
            .acquire_selection_for_step_before(
                store,
                context.request_id,
                actor,
                &context.station.name,
                Some(&context.validated_step),
                deadline,
            )
            .await?
        {
            crate::native_selection_store::NativeSelectionAcquisition::Replayed(receipt) => {
                let current = store
                    .read_selection(
                        &observation.ingress,
                        context.request_id,
                        &context.station.name,
                    )
                    .await?;
                let original = current.original.ok_or_else(|| {
                    JobsError::Storage("competing original receipt disappeared".into())
                })?;
                if original != receipt {
                    return Err(JobsError::Storage(
                        "competing original receipt changed".into(),
                    ));
                }
                return Ok(crate::station_claim::SelectionResult::Replayed(original));
            }
            crate::native_selection_store::NativeSelectionAcquisition::Fresh(tx, bay_lock) => {
                (tx, bay_lock)
            }
        };
        let (tx, step, receipt) = deadline.before_dispatch(async move {
        let mut tx = tx;
        observation.ingress.enter(Phase::LockedInputsRead);
        let mut consumption = store.consume_authority_in(&mut tx, observation, context, actor, stamp).await?;
        deadline.constrain_sql(&mut tx).await?;
        let workflow_rows: Vec<serde_json::Value> = sqlx::query_scalar(
            "SELECT to_jsonb(w) FROM workflows w WHERE status = 'active' ORDER BY kind",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| JobsError::Storage(error.to_string()))?;
        let workflows: Vec<crate::registry::WorkflowSpec> = workflow_rows
            .into_iter()
            .map(serde_json::from_value)
            .collect::<Result<_, _>>()
            .map_err(|error| JobsError::Storage(error.to_string()))?;
        deadline.constrain_sql(&mut tx).await?;
        let station_rows: Vec<serde_json::Value> = sqlx::query_scalar(
            "SELECT to_jsonb(s) FROM stations s WHERE status = 'active' ORDER BY name",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| JobsError::Storage(error.to_string()))?;
        let stations: Vec<crate::stations::StationSpec> = station_rows
            .into_iter()
            .map(serde_json::from_value)
            .collect::<Result<_, _>>()
            .map_err(|error| JobsError::Storage(error.to_string()))?;
        crate::station_claim::validate_definitions(
            context,
            &workflows,
            &stations,
            actor,
            stamp.timestamp,
        )?;
        if let Some(tree) = &context.tree_selection {
            let pins: Vec<_> = tree.inputs.protocols.iter().map(|row| {
                serde_json::json!({"kind": row.kind, "version": row.version})
            }).collect();
            deadline.constrain_sql(&mut tx).await?;
            let rows: Vec<serde_json::Value> = sqlx::query_scalar(
                "SELECT to_jsonb(w) FROM workflows w JOIN jsonb_to_recordset($1) AS pins(kind text, version integer) USING(kind, version) ORDER BY kind, version",
            ).bind(serde_json::json!(pins)).fetch_all(&mut *tx).await
                .map_err(|error| JobsError::Storage(error.to_string()))?;
            let protocols: Vec<crate::registry::WorkflowSpec> = rows.into_iter()
                .map(serde_json::from_value).collect::<Result<_, _>>()
                .map_err(|error| JobsError::Storage(error.to_string()))?;
            crate::station_claim::validate_tree_protocols(context, &protocols)?;
            consumption["pinned_protocols"] = serde_json::json!(protocols);
        }
        observation.ingress.enter(Phase::LockedOpenPacketsRead);
        // No `concurrency` consumption since backlog 3e927996: the agents
        // row's `max_concurrent_runs` bounds nothing, and a robot is
        // bounded by its `robots:<model>` pool alone (design a3c5e58a Q3).
        let population = crate::selection_population::LockedPopulation::read(
            &mut tx,
            observation.population.as_deref(),
            &context.scope,
            context.validated_job.id.inner().as_uuid(),
            &deadline,
        )
        .await?;
        // How much of the locked read was a load: names no packet.
        tracing::info!(
            request_id = %context.request_id,
            open_packets = population.packets.len(),
            reread = population.reread,
            "station pull read its population under the locks"
        );
        let packets = population.packets;
        observation.ingress.enter(Phase::LockedJudgement);
        let feed_stop = if let Some(tree) = &context.tree_selection
            && tree.inputs.feed_stop.is_some()
        {
            // jobs, steps, workflows and stations are already fenced.
            // The open population is reused and the pass is reread here,
            // before any mutation, from the owning transaction.
            deadline.constrain_sql(&mut tx).await?;
            let runs = open_feed_runs_on(&mut *tx).await?;
            crate::station_feed::confirmed_pull_stop(
                crate::station_feed::native_pull_constraints(
                    &context.scope, &stations, &context.active_workflows,
                ),
                &stations,
                &tree.inputs.protocols,
                &packets,
                &runs,
            )
        } else {
            None
        };
        let population = context.revalidated_evidence_at_feed(&packets, stamp.timestamp, feed_stop.as_ref())?;
        consumption["definitions"] = serde_json::json!({
            "workflows": workflows,
            "stations": stations,
        });
        for (key, evidence) in population {
            consumption[key.as_str()] = evidence;
        }
        let claim_station = context.claim_station_id();
        observation.ingress.enter(Phase::ClaimWrites);
        let attempted = claim_step_in_transaction(
            &mut tx,
            &context.validated_step.id,
            actor,
            displaceable,
            None,
            stamp,
            events,
            claim_station.as_deref(),
            Some(NativeClaimLocks {
                budget: deadline.sql_budget(),
                bay: bay_lock,
                request: context.request_id,
                feed_locked: context.validated_step.spec_slug.as_deref()
                    == Some(crate::car_release::BUILDING_SLUG),
            }),
        )
        .await;
        let (step,refusal)=match attempted {
            Ok(step)=>(step,None),
            Err(JobsError::ResourceRefused(reason))=>{
                deadline.constrain_sql(&mut tx).await?;
                let row=sqlx::query_as::<_,VersionedStepRow>(&format!("{VERSIONED_STEP_SELECT} WHERE id=$1"))
                    .bind(*context.validated_step.id.inner().as_uuid()).fetch_one(&mut *tx).await.map_err(|e|JobsError::Storage(e.to_string()))?;
                (row_to_step(row.step)?,Some(reason))
            },
            Err(error)=>return Err(error),
        };
        if refusal.is_none() {consumption["calendar"] = store.consume_calendar_in(&mut tx, observation, &step, stamp).await?;}
        let (receipt, event) = context.record_attempt_consumed(actor, stamp, &step, consumption,refusal.as_ref())?;
        deadline.constrain_sql(&mut tx).await?;
        sqlx::query("INSERT INTO station_claim_receipts (request_id, receipt) VALUES ($1, $2)")
            .bind(context.request_id)
            .bind(receipt.json())
            .execute(&mut *tx)
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
        for fact in &event {
            deadline.constrain_sql(&mut tx).await?;
            boss_events::outbox::record_event_with_budget_in_tx(&mut tx, fact, Some(deadline.sql_budget()))
                .await.map_err(JobsError::Storage)?;
        }
        // Still inside the cancelable preparation: COMMIT must not inherit
        // the budget's lock_timeout (0325ca3e).
        boss_events::statement_budget::release_before_commit(&mut tx)
            .await.map_err(JobsError::Storage)?;
        deadline.verify_before_commit_dispatch()?;
        Ok((tx, step, receipt))
        }).await?;
        store.verify_policy_at_dispatch(observation, context, &step)?;
        observation.ingress.enter(Phase::Commit);
        // COMMIT is outside the cancelable preparation. Losing its reply says
        // nothing about whether it committed; the original receipt decides.
        if let Err(error) = tx.commit().await {
            match tokio::time::timeout(
                std::time::Duration::from_secs(5),
                self.station_claim_receipt(context.request_id),
            )
            .await
            {
                Ok(Ok(Some(original))) => {
                    crate::station_claim::replay(
                        &original,
                        actor,
                        &context.station.name,
                        context.request_id,
                    )?;
                    return Ok(crate::station_claim::SelectionResult::Replayed(original));
                }
                _ => {
                    return Err(JobsError::Storage(format!(
                        "native selection commit outcome uncertain; retry original request {}: {error}",
                        context.request_id
                    )));
                }
            }
        }
        if receipt["outcome"] == "resource-refused" {
            return Ok(crate::station_claim::SelectionResult::Refused { receipt });
        }
        Ok(crate::station_claim::SelectionResult::Claimed {
            step: Box::new(step),
            receipt,
        })
    }

    async fn claim_step_displacing_with_intent_at(
        &self,
        step_id: &StepId,
        actor: &str,
        displaceable: &[String],
        intent: Option<crate::recovery_hold::ClaimIntent>,
        stamp: &boss_core::publisher::EventStamp,
        events: &[boss_core::event::Event],
    ) -> Result<Step, JobsError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        // Judged at the claim station the door recorded on its fact
        // (backlog 30c1efe8).
        let station = crate::flow_resources::claim_station_of(events);
        let result = claim_step_in_transaction(
            &mut tx,
            step_id,
            actor,
            displaceable,
            intent,
            stamp,
            events,
            station.as_deref(),
            None,
        )
        .await;
        match result {
            Ok(step) => {
                tx.commit().await.map_err(|e| {
                    JobsError::Storage(format!(
                        "claim COMMIT acknowledgement failed; effect uncertain: {e}"
                    ))
                })?;
                Ok(step)
            }
            Err(error @ JobsError::ResourceRefused(_)) => {
                tx.commit().await.map_err(|e| {
                    JobsError::Storage(format!(
                        "resource refusal COMMIT acknowledgement failed; effect uncertain: {e}"
                    ))
                })?;
                Err(error)
            }
            Err(error) => match tx.rollback().await {
                Ok(()) => Err(error),
                Err(rollback) => Err(JobsError::Storage(format!(
                    "{error}; rollback acknowledgement failed: {rollback}"
                ))),
            },
        }
    }

    async fn append_sign_off(
        &self,
        step_id: &StepId,
        stamp: &boss_core::job::SignOffStamp,
        event_stamp: &boss_core::publisher::EventStamp,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        // THE STAMP LANDS ONLY ON THE SHAPE IT SIGNS (backlog 4174c4a9).
        // The sign-off door built it from a read taken before its policy
        // and presence checks; a write in that gap moved the row, and an
        // append that did not look would leave the stamp alive on a
        // shape it never signed — past the edit that should have voided
        // it — for a later write back to the signed shape to make count.
        // Judged under the row lock the append writes through.
        let Some(current) = shape_under_lock(&mut tx, step_id).await? else {
            return Err(JobsError::StepNotFound(*step_id));
        };
        if current != stamp.shape_hash {
            return Err(JobsError::StampOffShape {
                id: *step_id,
                signed: stamp.shape_hash.clone(),
                current,
            });
        }
        // A TICKET STAMPS ITS STEP ONCE (backlog 3977b3d2). The row is
        // locked above, in this transaction, so the stamps read here are
        // the ones the append lands beside: a concurrent replay waits on
        // the lock and then sees this stamp's nonce.
        if stamp.presence_nonce.is_some() {
            let (on_step,): (serde_json::Value,) =
                sqlx::query_as("SELECT sign_offs FROM steps WHERE id = $1")
                    .bind(*step_id.inner().as_uuid())
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|e| JobsError::Storage(e.to_string()))?;
            let on_step: Vec<boss_core::job::SignOffStamp> =
                serde_json::from_value(on_step).map_err(|e| JobsError::Storage(e.to_string()))?;
            if let Some(nonce) = spent_nonce(&on_step, stamp) {
                return Err(JobsError::NonceSpent {
                    id: *step_id,
                    nonce,
                });
            }
        }
        let row = sqlx::query_as::<_, StepRow>(
            r#"
            UPDATE steps SET sign_offs = sign_offs || $2::jsonb, updated_at = $3
            WHERE id = $1
            RETURNING id, job_id, kind, title, spec_slug, assignee_id, status, sort_order,
                      blocked_by, sign_offs_required, assurance_required, sign_offs, fields,
                      completed_on, metadata, notes, step_plugin_version, embedded_job,
                      completed_by, completed_at
            "#,
        )
        .bind(*step_id.inner().as_uuid())
        .bind(serde_json::to_value(stamp).map_err(|e| JobsError::Storage(e.to_string()))?)
        .bind(event_stamp.timestamp)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        let Some(row) = row else {
            return Err(JobsError::StepNotFound(*step_id));
        };
        // THE LOG CARRIES THE STAMP (backlog f146a13a). The rebuild
        // replays state events and skips markers, and this path recorded
        // only the door's STEP_SIGNED_OFF marker — so a stamp no later
        // edit or completion carried was dropped by every replay. The
        // STEP_UPDATED is built from the row THIS UPDATE returned, under
        // its lock, and records first, the caller's marker after it: the
        // merge door's rule.
        let written = row_to_step(row)?;
        let updated = event_stamp.event(
            crate::events::STEP_UPDATED,
            crate::events::step_state_payload(&written),
        );
        // OUTBOX (phase 2): the caller's STEP_SIGNED_OFF marker
        // records with the stamp append.
        for event in std::iter::once(&updated).chain(events) {
            boss_events::outbox::record_event_in_tx(&mut tx, event)
                .await
                .map_err(JobsError::Storage)?;
        }
        tx.commit()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok(())
    }

    async fn active_step_plugin_version(&self, kind: &str) -> Result<i32, JobsError> {
        active_plugin_version(&self.pool, kind).await
    }

    async fn repair_step_plugin_versions(
        &self,
        write: bool,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::plugin_version_repair::RepairReport, JobsError> {
        crate::plugin_version_repair::pg::repair(&self.pool, write, stamp).await
    }

    async fn write_operating_rule(
        &self,
        name: &str,
        mutation: crate::operating_rules::Mutation,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<serde_json::Value, crate::operating_rules::WriteError> {
        crate::operating_rules::postgres::write(&self.pool, name, mutation, stamp).await
    }

    async fn save_factory_seat_draft(
        &self,
        input: &str,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::factory_seats::FactorySeatDraft, crate::factory_seats::SeatDraftError> {
        crate::factory_seats::PgFactorySeatRevisions::new(self.pool.clone())
            .save_draft(input, stamp)
            .await
    }

    async fn read_factory_seat_draft(
        &self,
        revision: std::num::NonZeroU64,
        digest: &str,
    ) -> Result<crate::factory_seats::FactorySeatDraft, crate::factory_seats::SeatDraftError> {
        crate::factory_seats::PgFactorySeatRevisions::new(self.pool.clone())
            .read_draft(revision, digest)
            .await
    }

    async fn read_published_factory_seats(
        &self,
        revision: Option<std::num::NonZeroU64>,
    ) -> Result<crate::factory_seats::FactorySeatDraft, crate::factory_seats::SeatDraftError> {
        crate::factory_seats::PgFactorySeatRevisions::new(self.pool.clone())
            .read_published(revision, &crate::agents::PgAgents::new(self.pool.clone()))
            .await
    }

    async fn publish_factory_seat_draft(
        &self,
        revision: std::num::NonZeroU64,
        digest: &str,
        approval: Option<uuid::Uuid>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::factory_seats::FactorySeatDraft, crate::factory_seats::SeatDraftError> {
        crate::factory_seats::PgFactorySeatRevisions::new(self.pool.clone())
            .publish_draft(revision, digest, approval, stamp)
            .await
    }

    async fn record_events(&self, events: &[boss_core::event::Event]) -> Result<(), JobsError> {
        if events.is_empty() {
            return Ok(());
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        for event in events {
            boss_events::outbox::record_event_in_tx(&mut tx, event)
                .await
                .map_err(JobsError::Storage)?;
        }
        tx.commit()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok(())
    }

    async fn record_estate_comparison_once(
        &self,
        observation: uuid::Uuid,
        event: &boss_core::event::Event,
    ) -> Result<bool, JobsError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        let inserted = sqlx::query("INSERT INTO estate_comparison_receipts (observation_id, event_id) VALUES ($1, $2) ON CONFLICT (observation_id) DO NOTHING")
            .bind(observation).bind(event.id).execute(&mut *tx).await.map_err(|e| JobsError::Storage(e.to_string()))?.rows_affected() == 1;
        if inserted {
            boss_events::outbox::record_event_in_tx(&mut tx, event)
                .await
                .map_err(JobsError::Storage)?;
        }
        tx.commit()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok(inserted)
    }

    async fn list_steps(&self, job_id: &JobId) -> Result<Vec<Step>, JobsError> {
        Ok(self
            .list_steps_versioned(job_id)
            .await?
            .into_iter()
            .map(|(step, _)| step)
            .collect())
    }

    async fn list_steps_for_jobs(&self, job_ids: &[JobId]) -> Result<Vec<Step>, JobsError> {
        steps_for_jobs_on(&self.pool, job_ids).await
    }

    async fn open_feed_runs(&self) -> Result<Vec<crate::station_feed::OpenFeedRun>, JobsError> {
        open_feed_runs_on(&self.pool).await
    }

    async fn list_steps_versioned(
        &self,
        job_id: &JobId,
    ) -> Result<Vec<(Step, StepVersion)>, JobsError> {
        let rows = sqlx::query_as::<_, VersionedStepRow>(&format!(
            "{VERSIONED_STEP_SELECT} WHERE job_id = $1 ORDER BY sort_order"
        ))
        .bind(*job_id.inner().as_uuid())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        rows.into_iter()
            .map(|r| Ok((row_to_step(r.step)?, StepVersion::new(r.row_version))))
            .collect()
    }

    async fn list_assignments(
        &self,
        assignee_id: Option<&str>,
        roles: &[String],
        limit: i64,
    ) -> Result<Vec<AssignmentRow>, JobsError> {
        // One indexed JOIN: open Jobs × their workable steps, filtered
        // to assigned-to-me or role-matched and either unassigned or
        // active. A ready step assigned to a peer is excluded. The
        // `authority_role` lives in step metadata JSONB. Ordered by
        // (opened_on, created_at, id, sort_order) for a stable
        // executor queue: opened_on is a DATE, so without the
        // admission-instant tiebreak the LIMIT cut a busy day at an
        // arbitrary point (same defect as list_jobs, same fix).
        let rows = sqlx::query_as::<_, AssignmentRowSql>(
            "SELECT s.id, s.job_id, s.kind, s.title, s.spec_slug, s.assignee_id, s.status, \
                    s.sort_order, s.blocked_by, s.sign_offs_required, s.assurance_required, s.sign_offs, \
                    s.fields, s.completed_on, s.metadata, s.notes, s.completed_by, s.completed_at, \
                    s.step_plugin_version, s.embedded_job, \
                    j.title AS job_title, j.due_on, j.opened_on, j.kind AS workflow, j.workflow_version, \
                    j.subject_kind, j.subject_id, j.priority_number AS priority, \
                    j.partition, j.tags, j.metadata -> 'red_trains' AS red_trains, \
                    j.metadata -> 'company_outcome' AS company_outcome, \
                    CASE WHEN jsonb_typeof(j.metadata) NOT IN ('object', 'null') THEN '[]'::jsonb \
                    ELSE jsonb_build_object('recovered_at', j.metadata -> 'recovered_at', \
                    'held_days', j.metadata -> 'held_days', 'hold_ended', j.metadata -> 'hold_ended') END AS recovery_metadata, \
                    jsonb_build_object('waiting_on', j.metadata -> 'waiting_on', \
                    'waiting_on_step', j.metadata -> 'waiting_on_step', \
                    'waiting_until', j.metadata -> 'waiting_until') AS block_metadata \
             FROM steps s \
             JOIN jobs j ON s.job_id = j.id \
             WHERE j.status = 'open' \
               AND s.status IN ('ready', 'active') \
               AND ( \
                     ($1::text IS NOT NULL AND s.assignee_id = $1) \
                  OR ( (s.metadata ->> 'authority_role') = ANY($2) \
                       AND (s.assignee_id IS NULL OR s.status = 'active') ) \
               ) \
             ORDER BY j.opened_on, j.created_at, j.id, s.sort_order \
             LIMIT $3",
        )
        .bind(assignee_id)
        .bind(roles)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        rows.into_iter()
            .map(|r| {
                let deferred = r.deferred();
                Ok(AssignmentRow {
                    job_id: JobId::from_uuid(r.step.job_id),
                    job_title: r.job_title,
                    due_on: r.due_on,
                    opened_on: r.opened_on,
                    company_outcome: crate::company_outcome::assignment_tag(
                        &r.workflow,
                        r.company_outcome.as_ref(),
                    ),
                    workflow: r.workflow,
                    workflow_version: r.workflow_version,
                    subject_kind: r.subject_kind,
                    subject_id: r.subject_id,
                    priority: parse_priority(r.priority),
                    partition: parse_partition(&r.partition),
                    tags: r.tags,
                    red_trains: crate::yard::red_trains_count(r.red_trains.as_ref()),
                    recovery_window: crate::recovery_hold::observation(&r.recovery_metadata),
                    blocked_on: crate::block::describe(&r.block_metadata),
                    deferred,
                    step: row_to_step(r.step)?,
                })
            })
            .collect()
    }

    async fn list_assigned_workable(&self, limit: i64) -> Result<Vec<AssignmentRow>, JobsError> {
        // One indexed JOIN: open Jobs × their workable steps that already
        // carry an assignee — the whole assigned backlog in a single
        // round-trip. The sim workforce pulls this each pass and drives
        // every assigned step, decoupled from who assigned it.
        let rows = sqlx::query_as::<_, AssignmentRowSql>(
            "SELECT s.id, s.job_id, s.kind, s.title, s.spec_slug, s.assignee_id, s.status, \
                    s.sort_order, s.blocked_by, s.sign_offs_required, s.assurance_required, s.sign_offs, \
                    s.fields, s.completed_on, s.metadata, s.notes, s.completed_by, s.completed_at, \
                    s.step_plugin_version, s.embedded_job, \
                    j.title AS job_title, j.due_on, j.opened_on, j.kind AS workflow, j.workflow_version, \
                    j.subject_kind, j.subject_id, j.priority_number AS priority, \
                    j.partition, j.tags, j.metadata -> 'red_trains' AS red_trains, \
                    j.metadata -> 'company_outcome' AS company_outcome, \
                    CASE WHEN jsonb_typeof(j.metadata) NOT IN ('object', 'null') THEN '[]'::jsonb \
                    ELSE jsonb_build_object('recovered_at', j.metadata -> 'recovered_at', \
                    'held_days', j.metadata -> 'held_days', 'hold_ended', j.metadata -> 'hold_ended') END AS recovery_metadata, \
                    jsonb_build_object('waiting_on', j.metadata -> 'waiting_on', \
                    'waiting_on_step', j.metadata -> 'waiting_on_step', \
                    'waiting_until', j.metadata -> 'waiting_until') AS block_metadata \
             FROM steps s \
             JOIN jobs j ON s.job_id = j.id \
             WHERE j.status = 'open' \
               AND s.status IN ('ready', 'active') \
               AND s.assignee_id IS NOT NULL AND s.assignee_id <> '' \
             ORDER BY j.opened_on, j.created_at, j.id, s.sort_order \
             LIMIT $1",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        rows.into_iter()
            .map(|r| {
                let deferred = r.deferred();
                Ok(AssignmentRow {
                    job_id: JobId::from_uuid(r.step.job_id),
                    job_title: r.job_title,
                    due_on: r.due_on,
                    opened_on: r.opened_on,
                    company_outcome: crate::company_outcome::assignment_tag(
                        &r.workflow,
                        r.company_outcome.as_ref(),
                    ),
                    workflow: r.workflow,
                    workflow_version: r.workflow_version,
                    subject_kind: r.subject_kind,
                    subject_id: r.subject_id,
                    priority: parse_priority(r.priority),
                    partition: parse_partition(&r.partition),
                    tags: r.tags,
                    red_trains: crate::yard::red_trains_count(r.red_trains.as_ref()),
                    recovery_window: crate::recovery_hold::observation(&r.recovery_metadata),
                    blocked_on: crate::block::describe(&r.block_metadata),
                    deferred,
                    step: row_to_step(r.step)?,
                })
            })
            .collect()
    }

    async fn count_in_flight_steps_by_kind(&self, step_kind: &str) -> Result<i64, JobsError> {
        let (n,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM steps \
             WHERE kind = $1 AND status IN ('pending', 'ready', 'active')",
        )
        .bind(step_kind)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok(n)
    }

    async fn count_open_jobs_for_workflow(
        &self,
        kind: &str,
        version: i32,
    ) -> Result<i64, JobsError> {
        // Served by the `jobs_kind_version` index (03-jobs.sql).
        let (n,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM jobs \
             WHERE kind = $1 AND workflow_version = $2 \
               AND status NOT IN ('closed', 'cancelled')",
        )
        .bind(kind)
        .bind(version)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok(n)
    }

    async fn jobs_pinned_to_workflow(
        &self,
        kind: &str,
        version: i32,
    ) -> Result<crate::port::PinnedJobs, JobsError> {
        pinned_to_workflow(&self.pool, kind, version)
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))
    }

    async fn workflow_terminal_report(
        &self,
        kind: &str,
        since: Option<chrono::NaiveDate>,
        partition: Option<Partition>,
    ) -> Result<Vec<crate::port::VersionTerminalReport>, JobsError> {
        // One statement for the whole report — the version dimension
        // is the PINNED `workflow_version`, served by the
        // `jobs_kind_version` index, so there is no per-version
        // fan-out. Contract pinned against the port's pure
        // `terminal_report_from_jobs` by tests/terminal_report_pg.rs:
        // outcomes read `metadata->>'outcome'` over closed rows only,
        // cycle days prefer the precise `opened_at` / `closed_at`
        // metadata stamps (RFC3339 instants written at admission and
        // at the close hooks — the dates have one-day resolution by
        // construction), COALESCEd to `(closed_on - opened_on)` for
        // packets that predate the stamps, and the percentiles are
        // `percentile_cont`, which the port helper mirrors
        // formula-for-formula.
        // The arm axis (Tier 2, 6ea5a12a) rides in every GROUP BY, and
        // the joins compare it with IS NOT DISTINCT FROM because the
        // unstamped cohort's arm is NULL and `NULL = NULL` would drop
        // its rows. Ordering matches the port helper's BTreeMap
        // reverse-iteration: version desc, then arm desc, NULLS LAST.
        let rows: Vec<(
            i32,
            Option<String>,
            i64,
            serde_json::Value,
            serde_json::Value,
            i64,
            i64,
            Option<f64>,
            Option<f64>,
        )> = sqlx::query_as(
            r#"
            WITH base AS (
              SELECT workflow_version,
                     metadata->>'experiment_arm' AS arm,
                     status,
                     metadata->>'outcome' AS outcome,
                     COALESCE(
                       (EXTRACT(EPOCH FROM ((metadata->>'closed_at')::timestamptz
                                          - (metadata->>'opened_at')::timestamptz))
                          / 86400.0)::float8,
                       (closed_on - opened_on)::float8
                     ) AS cycle_days
              FROM jobs
              WHERE kind = $1
                AND ($2::date IS NULL OR opened_on >= $2)
                AND ($3::text IS NULL OR partition = $3)
            ),
            statuses AS (
              SELECT workflow_version, arm,
                     jsonb_object_agg(status, n) AS by_status,
                     SUM(n)::BIGINT AS total
              FROM (
                SELECT workflow_version, arm, status, COUNT(*) AS n
                FROM base GROUP BY workflow_version, arm, status
              ) t
              GROUP BY workflow_version, arm
            ),
            outcomes AS (
              SELECT workflow_version, arm,
                     jsonb_object_agg(outcome, n)
                       FILTER (WHERE outcome IS NOT NULL) AS outcomes,
                     COALESCE(SUM(n) FILTER (WHERE outcome IS NULL), 0)::BIGINT
                       AS closed_without_outcome
              FROM (
                SELECT workflow_version, arm, outcome, COUNT(*) AS n
                FROM base WHERE status = 'closed'
                GROUP BY workflow_version, arm, outcome
              ) t
              GROUP BY workflow_version, arm
            ),
            cycles AS (
              SELECT workflow_version, arm,
                     COUNT(*)::BIGINT AS samples,
                     percentile_cont(0.5) WITHIN GROUP (ORDER BY cycle_days) AS median,
                     percentile_cont(0.9) WITHIN GROUP (ORDER BY cycle_days) AS p90
              FROM base
              WHERE status = 'closed' AND cycle_days IS NOT NULL
              GROUP BY workflow_version, arm
            )
            SELECT s.workflow_version,
                   s.arm,
                   s.total,
                   s.by_status,
                   COALESCE(o.outcomes, '{}'::jsonb) AS outcomes,
                   COALESCE(o.closed_without_outcome, 0) AS closed_without_outcome,
                   COALESCE(c.samples, 0) AS samples,
                   c.median,
                   c.p90
            FROM statuses s
            LEFT JOIN outcomes o
              ON o.workflow_version = s.workflow_version
             AND o.arm IS NOT DISTINCT FROM s.arm
            LEFT JOIN cycles c
              ON c.workflow_version = s.workflow_version
             AND c.arm IS NOT DISTINCT FROM s.arm
            ORDER BY s.workflow_version DESC, s.arm DESC NULLS LAST
            "#,
        )
        .bind(kind)
        .bind(since)
        .bind(partition.map(Partition::as_str))
        .fetch_all(&self.pool)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;

        fn counts_map(
            v: serde_json::Value,
        ) -> Result<std::collections::BTreeMap<String, i64>, JobsError> {
            match v {
                serde_json::Value::Object(map) => map
                    .into_iter()
                    .map(|(k, n)| {
                        n.as_i64().map(|n| (k, n)).ok_or_else(|| {
                            JobsError::Storage(format!("non-integer count in report: {n}"))
                        })
                    })
                    .collect(),
                other => Err(JobsError::Storage(format!(
                    "report expected a JSON object of counts, got: {other}"
                ))),
            }
        }

        rows.into_iter()
            .map(
                |(
                    version,
                    arm,
                    total,
                    by_status,
                    outcomes,
                    closed_without_outcome,
                    samples,
                    median,
                    p90,
                )| {
                    Ok(crate::port::VersionTerminalReport {
                        version,
                        arm,
                        total,
                        by_status: counts_map(by_status)?,
                        outcomes: counts_map(outcomes)?,
                        closed_without_outcome,
                        cycle_time_days: crate::port::CycleTimeDays {
                            samples,
                            median,
                            p90,
                        },
                    })
                },
            )
            .collect()
    }

    async fn job_daily_flow(
        &self,
        kind: &str,
        partition: Option<Partition>,
        scope: &JobScope,
        since: chrono::NaiveDate,
        through: chrono::NaiveDate,
        opened_by: Option<&str>,
    ) -> Result<Vec<crate::port::JobFlowDay>, JobsError> {
        // Keep the same row scope as list_jobs and jobs_summary.
        let (owner, owners, accounts) = match scope {
            JobScope::All => (None, None, None),
            JobScope::None => return Ok(crate::port::job_flow_from_jobs(&[], since, through)),
            JobScope::OwnerIs(id) => (Some(id.as_str()), None, None),
            JobScope::OwnerIn(ids) => (None, Some(ids.as_slice()), None),
            JobScope::AccountIn(ids) => (None, None, Some(ids.as_slice())),
        };
        let rows: Vec<(chrono::NaiveDate, i64, i64)> = sqlx::query_as(&format!(
            r#"
            WITH scoped AS (
                SELECT COALESCE((opened_at AT TIME ZONE 'UTC')::date, opened_on) AS filed,
                       CASE WHEN status = 'closed' THEN closed_on END AS closed
                FROM jobs
                WHERE kind = $1
                  AND ($2::text IS NULL OR partition = $2)
                  AND {scope}
                  AND ($8::text IS NULL OR metadata -> '{filer_key}' = to_jsonb($8::text))
            ),
            filings AS (
                SELECT filed AS day, COUNT(*) AS n FROM scoped
                WHERE filed BETWEEN $6 AND $7 GROUP BY filed
            ),
            closures AS (
                SELECT closed AS day, COUNT(*) AS n FROM scoped
                WHERE closed BETWEEN $6 AND $7 GROUP BY closed
            )
            SELECT series.day::date, COALESCE(filings.n, 0), COALESCE(closures.n, 0)
            FROM generate_series($6::date::timestamp, $7::date::timestamp, '1 day'::interval)
                 AS series(day)
            LEFT JOIN filings ON filings.day = series.day::date
            LEFT JOIN closures ON closures.day = series.day::date
            ORDER BY series.day
            "#,
            scope = job_scope_sql("", 3),
            filer_key = crate::opened_by::OPENED_BY_KEY
        ))
        .bind(kind)
        .bind(partition.map(|p| p.as_str()))
        .bind(owner)
        .bind(owners)
        .bind(accounts)
        .bind(since)
        .bind(through)
        .bind(opened_by)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok(rows
            .into_iter()
            .map(|(day, filed, closed)| crate::port::JobFlowDay { day, filed, closed })
            .collect())
    }

    async fn queue_age(
        &self,
        scope: &JobScope,
    ) -> Result<Vec<crate::port::QueueAgeRow>, JobsError> {
        // Same short-circuit as `list_jobs`: policy said "nothing",
        // so no round trip.
        if matches!(scope, JobScope::None) {
            return Ok(Vec::new());
        }
        // The three scope binds are `list_jobs`'s $7..$9, verbatim —
        // the lens must not grow a second definition of whose packets
        // these are. Membership is the packet 2a0b034e query:
        // ready/active steps of open packets. `since` is the recorded
        // ready flip when the projection has it, else `updated_at` —
        // an honest lower bound, labelled by `exact`.
        let (scope_owner, scope_owners, scope_accounts): (
            Option<&str>,
            Option<Vec<String>>,
            Option<Vec<String>>,
        ) = match scope {
            JobScope::All => (None, None, None),
            JobScope::None => unreachable!("short-circuited above"),
            JobScope::OwnerIs(u) => (Some(u.as_str()), None, None),
            JobScope::OwnerIn(us) => (None, Some(us.clone()), None),
            JobScope::AccountIn(ps) => (None, None, Some(ps.clone())),
        };
        type Row = (
            uuid::Uuid,
            String,
            String,
            String,
            uuid::Uuid,
            Option<String>,
            String,
            String,
            Option<String>,
            chrono::DateTime<chrono::Utc>,
            bool,
        );
        let rows: Vec<Row> = sqlx::query_as(&format!(
            r#"
            SELECT j.id, j.kind, j.title, j.partition,
                   s.id, s.spec_slug, s.title, s.status, s.assignee_id,
                   COALESCE(s.became_ready_at, s.updated_at) AS since,
                   (s.became_ready_at IS NOT NULL) AS exact
            FROM steps s
            JOIN jobs j ON j.id = s.job_id
            WHERE s.status IN ('ready', 'active')
              AND j.status = 'open'
              AND {scope}
            ORDER BY since ASC, s.id ASC
            "#,
            scope = job_scope_only_sql("j.", scope, 1)
        ))
        .bind(scope_owner)
        .bind(scope_owners.as_deref())
        .bind(scope_accounts.as_deref())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;

        rows.into_iter()
            .map(
                |(
                    job_id,
                    job_kind,
                    job_title,
                    partition,
                    step_id,
                    spec_slug,
                    step_title,
                    status,
                    assignee_id,
                    since,
                    exact,
                )| {
                    Ok(crate::port::QueueAgeRow {
                        job_id: JobId::from_uuid(job_id),
                        job_kind,
                        job_title,
                        step_id: StepId::from_uuid(step_id),
                        spec_slug,
                        step_title,
                        status: parse_step_status(&status)
                            .ok_or_else(|| step_status_err(&status))?,
                        assignee_id,
                        partition: parse_partition(&partition),
                        since,
                        exact,
                    })
                },
            )
            .collect()
    }

    async fn station_window_packets(
        &self,
        since: DateTime<Utc>,
        scope: &JobScope,
    ) -> Result<Vec<std::sync::Arc<crate::station_window::WindowPacket>>, JobsError> {
        self.windowed.read(&self.pool, since, scope).await
    }

    async fn count_jobs_by_kind(
        &self,
        status: Option<JobStatus>,
        scope: &JobScope,
    ) -> Result<Vec<(String, i64)>, JobsError> {
        // Same short-circuit as `list_jobs`: policy said "nothing".
        if matches!(scope, JobScope::None) {
            return Ok(Vec::new());
        }
        // The three scope binds are `list_jobs`'s $7..$9, verbatim, so
        // a caller's counts are the totals the list hands it (backlog
        // 19f08bd6 — this counted every packet for any caller).
        let (scope_owner, scope_owners, scope_accounts): (
            Option<&str>,
            Option<Vec<String>>,
            Option<Vec<String>>,
        ) = match scope {
            JobScope::All => (None, None, None),
            JobScope::None => unreachable!("short-circuited above"),
            JobScope::OwnerIs(u) => (Some(u.as_str()), None, None),
            JobScope::OwnerIn(us) => (None, Some(us.clone()), None),
            JobScope::AccountIn(ps) => (None, None, Some(ps.clone())),
        };
        let rows: Vec<(String, i64)> = sqlx::query_as(&format!(
            r#"
            SELECT kind, COUNT(*)::BIGINT FROM jobs
            WHERE ($1::text IS NULL OR status = $1)
              AND {scope}
            GROUP BY kind ORDER BY kind
            "#,
            scope = job_scope_sql("", 2)
        ))
        .bind(status.map(job_status_str))
        .bind(scope_owner)
        .bind(scope_owners.as_deref())
        .bind(scope_accounts.as_deref())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok(rows)
    }

    async fn kind_ledger(
        &self,
        scope: &JobScope,
    ) -> Result<Vec<crate::kind_ledger::KindLedger>, JobsError> {
        if matches!(scope, JobScope::None) {
            return Ok(Vec::new());
        }
        // `count_jobs_by_kind`'s scope binds, verbatim; the whole answer
        // is pinned equal to `kind_ledger::from_jobs` over `list_jobs`'s
        // rows under every scope shape
        // (the_kind_ledger_is_the_lists_fold_under_every_scope_pg).
        let (scope_owner, scope_owners, scope_accounts): (
            Option<&str>,
            Option<Vec<String>>,
            Option<Vec<String>>,
        ) = match scope {
            JobScope::All => (None, None, None),
            JobScope::None => unreachable!("short-circuited above"),
            JobScope::OwnerIs(u) => (Some(u.as_str()), None, None),
            JobScope::OwnerIn(us) => (None, Some(us.clone()), None),
            JobScope::AccountIn(ps) => (None, None, Some(ps.clone())),
        };
        let counts: Vec<(String, i32, bool, i64)> = sqlx::query_as(&format!(
            r#"
            SELECT kind, workflow_version, status = 'open', COUNT(*)::BIGINT FROM jobs
            WHERE {scope}
            GROUP BY kind, workflow_version, status = 'open'
            "#,
            scope = job_scope_sql("", 1)
        ))
        .bind(scope_owner)
        .bind(scope_owners.as_deref())
        .bind(scope_accounts.as_deref())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        // The newest closed packet of each kind, in `newest_closed_job`'s
        // order — one row per kind, not every closed packet.
        let newest = sqlx::query_as::<_, JobRow>(&format!(
            r#"
            SELECT DISTINCT ON (kind)
                   id, kind, workflow_version, subject_kind, subject_id, title, owner_id,
                   status, priority_number AS priority, opened_on, opened_at, due_on, closed_on,
                   metadata, tags, partition
            FROM jobs
            WHERE status = 'closed'
              AND {scope}
            ORDER BY kind, closed_on DESC NULLS LAST, opened_on DESC, created_at DESC, id
            "#,
            scope = job_scope_sql("", 1)
        ))
        .bind(scope_owner)
        .bind(scope_owners.as_deref())
        .bind(scope_accounts.as_deref())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        let counts: Vec<crate::kind_ledger::VersionCount> = counts
            .into_iter()
            .map(
                |(kind, version, open, count)| crate::kind_ledger::VersionCount {
                    kind,
                    version,
                    open,
                    count,
                },
            )
            .collect();
        let newest: Vec<Job> = newest.into_iter().map(row_to_job).collect();
        Ok(crate::kind_ledger::fold(&counts, &newest))
    }

    async fn resolve_blockers(
        &self,
        ids: &[StepId],
    ) -> Result<Vec<(StepId, StepStatus)>, JobsError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let uuids: Vec<uuid::Uuid> = ids.iter().map(|id| *id.inner().as_uuid()).collect();

        #[derive(sqlx::FromRow)]
        struct StatusRow {
            id: uuid::Uuid,
            status: String,
        }

        let rows =
            sqlx::query_as::<_, StatusRow>("SELECT id, status FROM steps WHERE id = ANY($1)")
                .bind(&uuids)
                .fetch_all(&self.pool)
                .await
                .map_err(|e| JobsError::Storage(e.to_string()))?;

        rows.into_iter()
            .map(|r| {
                let status =
                    parse_step_status(&r.status).ok_or_else(|| step_status_err(&r.status))?;
                Ok((StepId::from_uuid(r.id), status))
            })
            .collect()
    }

    async fn sim_clock_state(&self) -> Result<Option<crate::port::SimClockState>, JobsError> {
        // Single-row table by convention; LIMIT 1 belt + suspenders
        // in case a deploy ever has more than one row.
        let row: Option<(
            chrono::NaiveDate,
            Option<chrono::NaiveDate>,
            Option<chrono::NaiveDate>,
            bool,
            bool,
        )> = sqlx::query_as(
            "SELECT current_sim_date, epoch_start_date, epoch_end_date, paused, \
                    restart_in_progress \
             FROM sim_clock WHERE id = 1 LIMIT 1",
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok(row.map(
            |(current_sim_date, epoch_start_date, epoch_end_date, paused, restart_in_progress)| {
                // Date-only Postgres adapter: synthesize midnight UTC for the
                // `now` field. The live SimClockState used by the SPA is built
                // via http::sim_clock_state_from_clock, which calls clock-api
                // directly and carries the full sub-day time; this date-only
                // projection is read by tests and any caller that doesn't need
                // sub-day precision.
                let now = current_sim_date
                    .and_hms_opt(0, 0, 0)
                    .expect("midnight is always valid")
                    .and_utc();
                crate::port::SimClockState {
                    now,
                    current_sim_date,
                    epoch_start_date,
                    epoch_end_date,
                    paused,
                    restart_in_progress,
                }
            },
        ))
    }

    async fn set_sim_clock_paused(&self, paused: bool) -> Result<(), JobsError> {
        // Move paused_at in lockstep with paused: boss-clock's now() only
        // freezes when (paused, paused_at) = (true, Some). Setting paused
        // alone leaves the clock advancing, so the Pause button wouldn't
        // actually stop sim-time. On resume, clear it.
        sqlx::query(
            "UPDATE sim_clock \
             SET paused = $1, paused_at = CASE WHEN $1 THEN NOW() ELSE NULL END \
             WHERE id = 1",
        )
        .bind(paused)
        .execute(&self.pool)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok(())
    }

    async fn restart_sim_clock_epoch(&self) -> Result<(), JobsError> {
        // Read epoch_start + baseline cutoff before touching
        // anything destructive. epoch_start tells us where to
        // rewind to; baseline tells us which audit_log rows to
        // keep (everything <= it is canonical seed; everything
        // > it is live-tick accumulation).
        //
        // If epoch_baseline_audit_id is NULL (the canonical regen /
        // reset script's step 9 didn't complete OR the deploy
        // started from an older bundle that pre-dated the column),
        // self-heal by claiming MAX(audit_log.id) NOW as the
        // baseline. The user-facing effect: the first restart-epoch
        // click captures whatever audit_log state currently exists
        // as "the baseline" and rewinds future restarts to it. Not
        // ideal — the script should set this — but unblocks the
        // demo without forcing the user to ssh in.
        let row: Option<(Option<chrono::NaiveDate>, Option<i64>, bool)> = sqlx::query_as(
            "SELECT epoch_start_date, epoch_baseline_audit_id, \
                    COALESCE(restart_in_progress, false) \
             FROM sim_clock WHERE id = 1 LIMIT 1",
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        let Some((Some(start), baseline_opt, already_running)) = row else {
            return Err(JobsError::Storage(
                "sim_clock missing epoch_start_date — cannot restart epoch \
                 (run reset-to-baseline.sh once to capture the baseline)"
                    .to_string(),
            ));
        };
        let baseline = match baseline_opt {
            Some(b) => b,
            None => {
                // Self-heal: claim MAX(audit_log.id) as the baseline
                // and persist it. Subsequent restart-epoch calls hit
                // the Some(b) path.
                let max_id: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) FROM audit_log")
                    .fetch_one(&self.pool)
                    .await
                    .map_err(|e| JobsError::Storage(e.to_string()))?;
                sqlx::query("UPDATE sim_clock SET epoch_baseline_audit_id = $1 WHERE id = 1")
                    .bind(max_id)
                    .execute(&self.pool)
                    .await
                    .map_err(|e| JobsError::Storage(e.to_string()))?;
                tracing::warn!(
                    epoch_baseline_audit_id = max_id,
                    "sim_clock.epoch_baseline_audit_id was NULL; self-healed by capturing MAX(audit_log.id) at restart time. \
                     The reset/regen scripts should have set this — investigate which one skipped step 9."
                );
                max_id
            }
        };
        if already_running {
            return Err(JobsError::Storage(
                "restart already in progress".to_string(),
            ));
        }

        // Atomically claim the restart slot: paused=true,
        // restart_in_progress=true. The handler returns 202 to
        // the SPA right after this; the heavyweight work (truncate
        // + rebuild-all + clock-rewind) runs in a tokio::spawn
        // task. The SPA polls /api/jobs/live to see when
        // restart_in_progress flips back to false.
        // paused_at = NOW() is load-bearing, not cosmetic: boss-clock's
        // now() only freezes sim-time when (paused, paused_at) = (true,
        // Some) — with paused_at NULL it falls through to Utc::now() and
        // the clock keeps advancing, so the sim daemon never quiesces.
        // Without it the tick-wait below is a no-op and the audit_log
        // trim races live writes (trimming a job's create event while a
        // later-committed step event survives → orphaned steps → the
        // jobs rebuild aborts on the FK).
        sqlx::query(
            "UPDATE sim_clock \
             SET paused = true, paused_at = NOW(), \
                 restart_in_progress = true, updated_at = NOW() \
             WHERE id = 1",
        )
        .execute(&self.pool)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;

        let pool = self.pool.clone();
        let db_url = self
            .db_url
            .clone()
            .or_else(|| std::env::var("BOSS_POSTGRES_URL").ok())
            .unwrap_or_else(|| "postgres://boss:boss@127.0.0.1/boss".to_string());
        let nats_url = self
            .nats_url
            .clone()
            .or_else(|| std::env::var("BOSS_NATS_URL").ok());
        tokio::spawn(async move {
            if let Err(e) =
                run_restart_epoch_background(&pool, &db_url, nats_url.as_deref(), start, baseline)
                    .await
            {
                tracing::error!(error = %e, "restart_epoch background task failed");
                // Clear the flag on failure so the operator can
                // retry. Daemon stays paused; sim_clock state is
                // left in whatever state the failure produced.
                let _ =
                    sqlx::query("UPDATE sim_clock SET restart_in_progress = false WHERE id = 1")
                        .execute(&pool)
                        .await;
            }
        });

        Ok(())
    }

    async fn record_step_write_refusal_at(
        &self,
        refusal: &crate::refusals::StepWriteRefusal,
        now: DateTime<Utc>,
    ) -> Result<(), JobsError> {
        sqlx::query(
            "INSERT INTO step_write_refusals \
             (refused_at, job_id, step_id, actor_id, method, path, status_code, error_class, detail) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(now)
        .bind(refusal.job_id)
        .bind(refusal.step_id)
        .bind(&refusal.actor_id)
        .bind(&refusal.method)
        .bind(&refusal.path)
        .bind(i32::from(refusal.status_code))
        .bind(refusal.error_class.as_str())
        .bind(&refusal.detail)
        .execute(&self.pool)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok(())
    }

    async fn step_write_refusals(
        &self,
        limit: i64,
    ) -> Result<Vec<crate::refusals::RecordedRefusal>, JobsError> {
        let rows = sqlx::query_as::<_, RefusalRow>(
            "SELECT id, refused_at, job_id, step_id, actor_id, method, path, status_code, \
             error_class, detail FROM step_write_refusals ORDER BY refused_at DESC, id DESC \
             LIMIT $1",
        )
        .bind(limit.max(0))
        .fetch_all(&self.pool)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
        Ok(rows.into_iter().map(RefusalRow::into_domain).collect())
    }
}

#[derive(sqlx::FromRow)]
struct RefusalRow {
    id: i64,
    refused_at: DateTime<Utc>,
    job_id: Option<uuid::Uuid>,
    step_id: Option<uuid::Uuid>,
    actor_id: String,
    method: String,
    path: String,
    status_code: i32,
    error_class: String,
    detail: String,
}

impl RefusalRow {
    fn into_domain(self) -> crate::refusals::RecordedRefusal {
        use crate::refusals::ErrorClass;
        // The column is CHECK-constrained to this vocabulary, so an
        // unknown value means the constraint and the enum drifted.
        // Degrade to `Other` rather than failing the read — a
        // measurement surface that 500s is worse than one row landing
        // in a coarser bucket, and the pinning test in `refusals` is
        // what catches the drift.
        let error_class = ErrorClass::ALL
            .into_iter()
            .find(|c| c.as_str() == self.error_class)
            .unwrap_or(ErrorClass::Other);
        crate::refusals::RecordedRefusal {
            id: self.id,
            refused_at: self.refused_at,
            refusal: crate::refusals::StepWriteRefusal {
                job_id: self.job_id,
                step_id: self.step_id,
                actor_id: self.actor_id,
                method: self.method,
                path: self.path,
                status_code: self.status_code as u16,
                error_class,
                detail: self.detail,
            },
        }
    }
}

/// Heavyweight reset path — runs in a tokio::spawn task off the
/// HTTP request that triggered it. Operator polls
/// `/api/jobs/live` to see when `sim_clock.restart_in_progress`
/// flips back to false.
///
/// Trim-not-truncate strategy: the seed bundle is 880k single-row
/// INSERTs (no COPY), so re-importing it costs 5+ minutes. Instead
/// we DELETE only `audit_log` rows past the canonical baseline id
/// (the live-tick accumulation), then run the per-service
/// rebuilders to replay the surviving (smaller) audit_log into
/// fresh projections. ~30s typical.
/// Trim `audit_log` back to the seed baseline for an epoch restart,
/// preserving platform meta-work.
///
/// Extracted from `run_restart_epoch_background` so the preservation
/// rule can be tested: the rest of that routine waits on quiescence,
/// talks to NATS and drives every rebuilder, none of which a test of
/// "what survives the trim" should have to stand up.
pub async fn trim_epoch_audit_log(pool: &PgPool, baseline: i64) -> Result<u64, JobsError> {
    // Trim audit_log past the seed baseline. The append-only
    // trigger (DELETE rejection per the correctness-protocol
    // invariant) has to be disabled briefly — this is the one
    // controlled exception, scoped to the demo-loop reset path.
    // The per-service rebuilders below wipe their own projection
    // tables in their replay transactions, so projections clear
    // and re-derive in one pass.
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| JobsError::Storage(format!("begin trim tx: {e}")))?;
    // Outbox first, deliberately: at restart time every outbox row is
    // the finished epoch's by definition, so pending rows must die
    // with it rather than relay into the new epoch. TRUNCATE takes
    // ACCESS EXCLUSIVE, so it queues behind any in-flight relay batch
    // (its FOR UPDATE row locks) — and any audit rows that batch
    // committed carry ids ≤ this moment, so the DELETE below removes
    // them. Ordering the truncate before the audit trim is what makes
    // a racing relay harmless.
    sqlx::query("TRUNCATE event_outbox")
        .execute(&mut *tx)
        .await
        .map_err(|e| JobsError::Storage(format!("truncate event_outbox: {e}")))?;
    sqlx::query("ALTER TABLE audit_log DISABLE TRIGGER audit_log_reject_row_mutation_trg")
        .execute(&mut *tx)
        .await
        .map_err(|e| JobsError::Storage(format!("disable trigger: {e}")))?;
    // Delete the simulated company; keep the real one — AND the shadow
    // lane (packet 508cc38c, Q5: the sim never participates in an
    // experiment, so its epoch restart is not allowed to touch one).
    // This is why the predicate is `partition = 'simulated'` and not
    // the derived `simulated` bool, which is true for shadow too.
    //
    // Sim-ness is a property of the JOB, decided from the origin of the
    // request that opened it and immutable thereafter. Everything
    // associated with a simulated Job is simulated — including a real
    // operator clicking around one. A fake brew order does not become
    // real because somebody looked at it.
    //
    // That framing is what makes this simple. Deciding per EVENT gave a
    // Job a mixed history, which forced the trim to preserve any Job a
    // human had touched or risk orphaning steps and aborting the
    // rebuild on `steps_job_id_fkey`. Carrying the bit on the Job
    // removes the case instead of handling it: a Job's rows all share
    // one fate, so no partial deletion is possible.
    //
    // Events with no Job fall back to their own marker — ledger
    // postings, asset receipts and the like are not Job-scoped, and
    // absence still means keep, because the conservative direction for
    // a DELETE is to keep. `_partition` is read first; an event that
    // predates it carries only `_simulated`, which before shadow
    // existed could only mean the simulated company.
    let trimmed = sqlx::query(
        "DELETE FROM audit_log a
          WHERE a.id > $1
            AND CASE
                  WHEN COALESCE(a.payload->>'job_id', a.payload->>'id') IN
                       (SELECT id::text FROM jobs)
                  THEN EXISTS (
                       SELECT 1 FROM jobs j
                        WHERE j.id::text = COALESCE(a.payload->>'job_id', a.payload->>'id')
                          AND j.partition = 'simulated')
                  ELSE COALESCE(a.payload->>'_partition',
                                CASE WHEN a.payload->>'_simulated' = 'true'
                                     THEN 'simulated' ELSE 'real' END) = 'simulated'
                END",
    )
    .bind(baseline)
    .execute(&mut *tx)
    .await
    .map_err(|e| JobsError::Storage(format!("trim audit_log: {e}")))?;
    // The kept count holds the rows just removed (backlog aad6c5db).
    boss_events::log_counts::forget(&mut tx)
        .await
        .map_err(|e| JobsError::Storage(format!("forget the log's row count: {e}")))?;
    sqlx::query("ALTER TABLE audit_log ENABLE TRIGGER audit_log_reject_row_mutation_trg")
        .execute(&mut *tx)
        .await
        .map_err(|e| JobsError::Storage(format!("re-enable trigger: {e}")))?;
    tx.commit()
        .await
        .map_err(|e| JobsError::Storage(format!("commit trim tx: {e}")))?;
    Ok(trimmed.rows_affected())
}

async fn run_restart_epoch_background(
    pool: &PgPool,
    db_url: &str,
    nats_url: Option<&str>,
    epoch_start: chrono::NaiveDate,
    baseline: i64,
) -> Result<(), JobsError> {
    // Wait one tick interval for the daemon to observe paused=true.
    let tick_interval: i32 =
        sqlx::query_scalar("SELECT tick_interval_seconds FROM sim_clock WHERE id = 1")
            .fetch_one(pool)
            .await
            .unwrap_or(10);
    let pause_wait = std::time::Duration::from_secs((tick_interval.max(1) + 2) as u64);
    tokio::time::sleep(pause_wait).await;

    // Wait for write-quiescence before trimming. Pausing the sim (the
    // paused_at freeze above) stops NEW work, but the dispatcher keeps
    // draining its in-flight step.done backlog — writing jobs/steps
    // (and their commerce/shipping side-effects) stamped at the frozen
    // instant. Trimming while those commit races them: the DELETE
    // removes a job's create event while a later-committed step event
    // survives → orphaned steps → the jobs rebuild aborts on
    // steps_job_id_fkey. Poll MAX(audit_log.id) until it stops growing
    // (backlog drained), then trim a settled log. The sim is paused so
    // no new step.done events arrive — the backlog is finite + drains.
    {
        let mut last_max: i64 = -1;
        let mut stable: u32 = 0;
        let mut quiesced = false;
        for _ in 0..60 {
            let cur: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) FROM audit_log")
                .fetch_one(pool)
                .await
                .map_err(|e| JobsError::Storage(format!("quiesce poll: {e}")))?;
            if cur == last_max {
                stable += 1;
                if stable >= 4 {
                    quiesced = true;
                    break;
                }
            } else {
                stable = 0;
                last_max = cur;
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
        if quiesced {
            tracing::info!(
                last_audit_id = last_max,
                "restart_epoch: writers quiesced; trimming"
            );
        } else {
            tracing::warn!(
                last_audit_id = last_max,
                "restart_epoch: audit_log still changing after ~60s; trimming anyway \
                 (a writer isn't honoring the pause — investigate)"
            );
        }
    }

    let trimmed = trim_epoch_audit_log(pool, baseline).await?;
    tracing::info!(
        rows_trimmed = trimmed,
        baseline,
        "restart_epoch: audit_log trimmed past seed baseline"
    );

    // Drop the JetStream delivery buffer for the same reason the outbox
    // was truncated above: whatever is still buffered belongs to the
    // epoch just deleted, and redelivering it against the trimmed
    // database 404s through the whole redelivery budget and
    // dead-letters. Best-effort — a restart that completes with a stale
    // buffer is far better than one that aborts because NATS was
    // briefly unreachable, so this logs and carries on.
    purge_epoch_delivery_buffer(nats_url).await;

    // Clear directly-written per-epoch ledger state that no audit-log
    // rebuilder owns (see clear_epoch_payroll_state), so the new cycle
    // starts from an empty payroll ledger instead of deduping against
    // last cycle's calendar-dated runs.
    clear_epoch_payroll_state(pool).await?;

    // Spawn boss-rebuild-all WITHOUT --audit-log-seed: the
    // surviving audit_log is the source of truth; we just need
    // to re-derive projections from it.
    let rebuild_bin = std::env::var("BOSS_REBUILD_ALL_BIN")
        .unwrap_or_else(|_| "/usr/local/bin/boss-rebuild-all".to_string());
    let status = tokio::process::Command::new(&rebuild_bin)
        .arg("--database-url")
        .arg(db_url)
        .status()
        .await
        .map_err(|e| JobsError::Storage(format!("spawn {rebuild_bin}: {e}")))?;
    if !status.success() {
        return Err(JobsError::Storage(format!(
            "boss-rebuild-all exited {status}"
        )));
    }

    // Rewind the formula clock to epoch_start, unpause, clear the flag.
    // Sim-time is computed (epoch_start_date + (now − wall_anchor −
    // paused_offset) × warp), not stored — so re-anchor wall_anchor to NOW
    // with a zero pause-offset and sim_now snaps back to epoch_start_date.
    // (Writing the long-dropped current_sim_date column is what used to
    // fail this step after the formula-clock migration.) The daemon's next
    // tick resumes the new epoch against the freshly rebuilt projections.
    sqlx::query(
        "UPDATE sim_clock \
         SET epoch_start_date = $1, wall_anchor = NOW(), \
             paused_offset_seconds = 0, paused = false, paused_at = NULL, \
             restart_in_progress = false, updated_at = NOW() \
         WHERE id = 1",
    )
    .bind(epoch_start)
    .execute(pool)
    .await
    .map_err(|e| JobsError::Storage(e.to_string()))?;
    Ok(())
}

/// Purge the `BOSS_EVENTS` JetStream buffer on a demo-loop reset.
///
/// Deliberately best-effort: it opens its own short-lived connection
/// rather than holding one open across the restart, because the purge
/// is a nice-to-have-correctness step on a path whose job is to get the
/// demo into a clean new epoch. Every failure mode (no URL configured,
/// NATS down, stream absent on a first run) logs and returns.
///
/// The URL is passed in, not read from the environment: this service
/// takes its broker address from config (`nats_url` in
/// `/etc/boss-jobs-api.toml`), so an env-var lookup would find nothing
/// on a real deployment and skip the purge silently.
///
/// Reset-path only. A purge on an ordinary restart would discard the
/// in-flight events the durability layer exists to protect.
async fn purge_epoch_delivery_buffer(nats_url: Option<&str>) {
    let Some(url) = nats_url else {
        tracing::warn!(
            "restart_epoch: no NATS URL configured; skipping delivery-buffer purge \
             (stale events may dead-letter against the trimmed database)"
        );
        return;
    };
    let client = match async_nats::connect(url).await {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, "restart_epoch: NATS connect failed; \
                 leaving the delivery buffer as-is (stale events may dead-letter)");
            return;
        }
    };
    let ctx = async_nats::jetstream::new(client);
    match boss_nats::durable::purge_stream(&ctx, boss_nats::durable::STREAM_NAME).await {
        Ok(()) => tracing::info!(
            stream = boss_nats::durable::STREAM_NAME,
            "restart_epoch: delivery buffer purged"
        ),
        Err(e) => tracing::warn!(
            error = %e,
            "restart_epoch: stream purge failed; stale events may dead-letter"
        ),
    }
}

/// Clear the directly-written per-epoch payroll projection tables on a
/// demo-loop reset.
///
/// `payroll_runs` (+ its `payroll_run_lines`, FK `ON DELETE CASCADE`) is
/// written straight by the ledger payroll-synthesize endpoint and is NOT
/// owned by any audit-log rebuilder — so the per-service replay above
/// (which wipes + re-derives `gl_journal_lines`, `financial_facts`, …)
/// leaves it untouched. Across epoch loops it accumulates prior-cycle
/// rows, and synthesize's calendar-dated idempotency key
/// (`payroll-YYYYMMDD`) then collides with last cycle's row → the new
/// cycle's payroll is deduped away and never reaches the GL. The reset
/// must clear it so each epoch starts from an empty payroll ledger.
///
/// Reset-path only (NOT the general `boss-rebuild-all` rebuilder), so an
/// ordinary projection repair never drops payroll history.
pub async fn clear_epoch_payroll_state(pool: &PgPool) -> Result<(), JobsError> {
    // Both tables in one TRUNCATE so the FK (lines → runs) is satisfied
    // without CASCADE.
    sqlx::query("TRUNCATE payroll_run_lines, payroll_runs")
        .execute(pool)
        .await
        .map_err(|e| JobsError::Storage(format!("clear epoch payroll state: {e}")))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Unit tests — parse_subject / subject_parts only (no DB required)
// ---------------------------------------------------------------------------

struct NativeClaimLocks {
    budget: boss_events::statement_budget::StatementBudget,
    bay: crate::step_executor::StationBayLock,
    /// The station request the claim is made under.
    request: uuid::Uuid,
    feed_locked: bool,
}

/// The feed is shared across model pools. Acquire its claim lock before
/// population, step and pool locks. A second claim reads the first
/// claim's committed building row under a fresh READ COMMITTED snapshot.
pub(crate) async fn lock_builder_feed_in(
    tx: &mut sqlx::PgConnection,
    budget: Option<boss_events::statement_budget::StatementBudget>,
) -> Result<(), JobsError> {
    boss_events::statement_budget::refresh(tx, budget)
        .await
        .map_err(JobsError::Storage)?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('jobs.builder-feed-admission'))")
        .execute(tx)
        .await
        .map_err(|error| JobsError::Storage(error.to_string()))?;
    Ok(())
}

/// The feed's verdict on a new builder claim, judged under the feed lock:
/// `Ok(Some(pass))` for an urgent pass the caller records on the step.
async fn admit_builder_feed_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    claiming: &Job,
    station: Option<&str>,
    budget: Option<boss_events::statement_budget::StatementBudget>,
    at: chrono::DateTime<chrono::Utc>,
) -> Result<Option<serde_json::Value>, JobsError> {
    use crate::registry::WorkflowStatus;
    use crate::station_feed;
    use boss_events::statement_budget::refresh;
    refresh(tx, budget).await.map_err(JobsError::Storage)?;
    let stations = crate::stations::active_station_rows_in(&mut **tx)
        .await
        .map_err(|error| JobsError::Storage(error.to_string()))?;
    let constraints: Vec<_> = station_feed::claim_constraints(&stations, station).collect();
    let Some(first) = constraints.first() else {
        return Ok(None);
    };
    let unread = |error| station_feed::unread_claim(first, error);

    // Runs before packets, as in the served feed. A gate handoff can
    // briefly count in both places, but cannot disappear between reads.
    refresh(tx, budget).await.map_err(unread)?;
    let runs = open_feed_runs_on(&mut **tx)
        .await
        .map_err(|error| unread(error.to_string()))?;
    refresh(tx, budget).await.map_err(unread)?;
    let population = open_population_in(tx)
        .await
        .map_err(|error| unread(error.to_string()))?;
    let ids: Vec<_> = population.iter().map(|job| job.id).collect();
    refresh(tx, budget).await.map_err(unread)?;
    let mut steps = std::collections::BTreeMap::<_, Vec<_>>::new();
    for step in steps_for_jobs_on(&mut **tx, &ids)
        .await
        .map_err(|error| unread(error.to_string()))?
    {
        steps.entry(step.job_id.to_string()).or_default().push(step);
    }
    let pins: std::collections::BTreeSet<_> = population
        .iter()
        .map(|job| (job.kind.as_str(), job.workflow_version))
        .collect();
    let (kinds, versions): (Vec<_>, Vec<_>) = pins.into_iter().unzip();
    refresh(tx, budget).await.map_err(unread)?;
    let workflow_rows: Vec<sqlx::types::Json<Box<serde_json::value::RawValue>>> =
        sqlx::query_scalar(
            "SELECT to_jsonb(w) FROM workflows w WHERE w.status = 'active'
         OR EXISTS (SELECT 1 FROM unnest($1::text[], $2::int[]) AS pin(kind, version)
                    WHERE pin.kind = w.kind AND pin.version = w.version)",
        )
        .bind(&kinds)
        .bind(&versions)
        .fetch_all(&mut **tx)
        .await
        .map_err(|error| unread(error.to_string()))?;
    let mut workflows = station_feed::FeedWorkflows::default();
    for raw in workflow_rows {
        let protocol = crate::resource_history::workflow(raw.0.get()).map_err(unread)?;
        if protocol.status == WorkflowStatus::Active {
            workflows
                .active
                .insert(protocol.kind.clone(), protocol.clone());
        }
        workflows
            .pinned
            .insert((protocol.kind.clone(), protocol.version), protocol);
    }
    let packets: Vec<_> = population
        .into_iter()
        .map(|job| {
            let steps = steps.remove(&job.id.to_string()).unwrap_or_default();
            (job, steps)
        })
        .collect();
    station_feed::admit_claim(
        claiming,
        &constraints,
        &stations,
        &runs,
        &packets,
        &workflows,
        at,
    )
}

async fn claim_step_in_transaction(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    step_id: &StepId,
    actor: &str,
    displaceable: &[String],
    intent: Option<crate::recovery_hold::ClaimIntent>,
    stamp: &boss_core::publisher::EventStamp,
    events: &[boss_core::event::Event],
    station: Option<&str>,
    native: Option<NativeClaimLocks>,
) -> Result<Step, JobsError> {
    // The station request this claim is made under; a claim by name has
    // none (design 928cb553 D1).
    let request = native.as_ref().map(|native| native.request);
    let (budget, bay_lock, feed_locked) = match native {
        Some(native) => (Some(native.budget), Some(native.bay), native.feed_locked),
        None => {
            let new_builder: bool = sqlx::query_scalar(
                "SELECT EXISTS (
                    SELECT 1 FROM steps s JOIN jobs j ON j.id = s.job_id
                    WHERE s.id = $1 AND s.spec_slug = $2 AND s.status = 'ready'
                      AND j.kind = $3 AND j.metadata ->> $4::text = $5
                )",
            )
            .bind(*step_id.inner().as_uuid())
            .bind(crate::car_release::BUILDING_SLUG)
            .bind(crate::agent_budget::RUN_KIND)
            .bind(crate::resources::RUN_PROFILE_KEY)
            .bind(crate::station_feed::FEEDING_PROFILE)
            .fetch_one(&mut **tx)
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?;
            if new_builder {
                lock_builder_feed_in(tx, None).await?;
            }
            (None, None, new_builder)
        }
    };
    // The actual parent row precedes the step-write lock, as completion
    // and re-pin do. The pin cannot move while its declaration is read;
    // published workflow bodies are append-only. Native station callers
    // additionally retain their existing definition/population fences.
    boss_events::statement_budget::refresh(tx, budget)
        .await
        .map_err(JobsError::Storage)?;
    let parent: Option<uuid::Uuid> = sqlx::query_scalar("SELECT job_id FROM steps WHERE id=$1")
        .bind(*step_id.inner().as_uuid())
        .fetch_optional(&mut **tx)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?;
    let parent = parent.ok_or(JobsError::StepNotFound(*step_id))?;
    boss_events::statement_budget::refresh(tx, budget)
        .await
        .map_err(JobsError::Storage)?;
    let job = sqlx::query_as::<_, JobRow>(&format!("{JOB_BY_ID_QUERY} FOR SHARE"))
        .bind(parent)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|e| JobsError::Storage(e.to_string()))?
        .map(row_to_job)
        .ok_or(JobsError::NotFound(JobId::from_uuid(parent)))?;
    let bay_lock = match bay_lock {
        Some(lock) => lock,
        None => {
            boss_events::statement_budget::refresh(tx, budget)
                .await
                .map_err(JobsError::Storage)?;
            let step = sqlx::query_as::<_, VersionedStepRow>(&format!(
                "{VERSIONED_STEP_SELECT} WHERE id=$1"
            ))
            .bind(*step_id.inner().as_uuid())
            .fetch_optional(&mut **tx)
            .await
            .map_err(|error| JobsError::Storage(error.to_string()))?
            .map(|row| row_to_step(row.step))
            .transpose()?
            .ok_or(JobsError::StepNotFound(*step_id))?;
            crate::step_executor::lock_bay_in_tx(tx, &step, budget).await?
        }
    };
    // The shape the stamps were attesting, under the lock the CAS
    // below then writes through: dropping the run edge moves it, and
    // the stamps it moved off die in this transaction (backlog
    // 4174c4a9). A missing row reads None and is named below.
    boss_events::statement_budget::refresh(tx, budget)
        .await
        .map_err(JobsError::Storage)?;
    let shape_before = shape_under_lock(tx, step_id).await?;
    boss_events::statement_budget::refresh(tx, budget)
        .await
        .map_err(JobsError::Storage)?;
    let before =
        sqlx::query_as::<_, VersionedStepRow>(&format!("{VERSIONED_STEP_SELECT} WHERE id=$1"))
            .bind(*step_id.inner().as_uuid())
            .fetch_optional(&mut **tx)
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?
            .map(|r| row_to_step(r.step))
            .transpose()?
            .ok_or(JobsError::StepNotFound(*step_id))?;
    boss_events::statement_budget::refresh(tx, budget)
        .await
        .map_err(JobsError::Storage)?;
    let eligible:bool=sqlx::query_scalar("WITH me AS (SELECT $2::text AS id UNION SELECT alias FROM actor_aliases WHERE actor_id=$2) SELECT (status='ready' AND (assignee_id IS NULL OR assignee_id IN(SELECT id FROM me) OR assignee_id=ANY($3::text[]))) OR (status='active' AND assignee_id IN(SELECT id FROM me)) FROM steps WHERE id=$1")
        .bind(*step_id.inner().as_uuid()).bind(actor).bind(displaceable).fetch_one(&mut **tx).await.map_err(|e|JobsError::Storage(e.to_string()))?;
    if !eligible {
        return Err(JobsError::ClaimConflict {
            holder: before.assignee_id.clone(),
            status: step_status_str(before.status).into(),
        });
    }
    if before.job_id != job.id {
        return Err(JobsError::SelectionConflict(
            "claim parent changed before its step lock".into(),
        ));
    }
    if let Some(intent) = intent {
        crate::recovery_hold::admit_claim(&job.metadata, stamp.timestamp, intent)?;
    }
    {
        boss_events::statement_budget::refresh(tx, budget)
            .await
            .map_err(JobsError::Storage)?;
        let protocol: Option<sqlx::types::Json<Box<serde_json::value::RawValue>>> =
            sqlx::query_scalar(
                "SELECT to_jsonb(w) FROM workflows w WHERE w.kind=$1 AND w.version=$2",
            )
            .bind(&job.kind)
            .bind(job.workflow_version)
            .fetch_optional(&mut **tx)
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        let protocol: Option<crate::registry::WorkflowSpec> = protocol
            .map(|raw| crate::resource_history::workflow(raw.0.get()))
            .transpose()
            .map_err(JobsError::Storage)?;
        crate::qualified_slice::admit(&job, &before, protocol.as_ref())?;
    }
    crate::block::admit_claim(&job)?;
    // THE BAY IS COUNTED UNDER THE STATION'S LOCK (backlog 5a571b1a):
    // the claim door's count was a read before this transaction, so two
    // claims could both read an equipment station's last bay free. Taken
    // before the resource pools' locks, so every claim takes the two in
    // one order; a refusal writes nothing.
    crate::step_executor::take_bay_in_tx(tx, &before, actor, &bay_lock, budget).await?;
    let feed_pass = if crate::station_feed::is_new_builder_claim(&job, &before) {
        if !feed_locked {
            return Err(JobsError::SelectionConflict(
                "building placement changed before the feed claim lock".into(),
            ));
        }
        Some(admit_builder_feed_in(tx, &job, station, budget, stamp.timestamp).await?)
    } else {
        None
    };
    let resource = match crate::flow_resources_pg::reserve_flow_vector_in_tx(
        tx,
        &before,
        actor,
        station,
        budget,
        stamp.timestamp,
    )
    .await
    {
        Ok(claim) => claim,
        Err(JobsError::ResourceRefused(reason)) => {
            crate::flow_resources_pg::record_flow_resource_refusal_in_tx(
                tx, &before, &reason, stamp, budget,
            )
            .await?;
            return Err(JobsError::ResourceRefused(reason));
        }
        Err(error) => return Err(error),
    };
    // The compare half of the CAS lives in the WHERE clause, so
    // two racing claims serialize on the row lock and exactly one
    // sees a matching predicate. Idempotent re-claim by the
    // holder matches too (ready or already active).
    //
    // THE HOLDER IN EITHER SPELLING (backlog d7fef617). The login
    // door (design 6fda05ae) signs an agent's claim by its
    // registered id, but a step nominated with the agent's LOGIN —
    // every executor-lane nomination before 2026-09-19, and 142
    // open-step assignments measured on 2026-09-11 — holds the
    // alias. Comparing the two answered 409 to the holder itself.
    // So `me` is the claimant plus every alias the registry maps to
    // it, read inside the same transaction, and the SET rewrites
    // the holder to the registered id: one spelling from here on.
    // Directional on purpose — an alias claiming a step the
    // registered id holds is not `me`, because nothing signs as
    // the alias any more.
    //
    // AND A NEW HOLDER DOES NOT INHERIT THE PREVIOUS RUN'S EDGE
    // (backlog 9562f6df). When the stored holder is not `me` —
    // which the WHERE below admits only as NULL — the claim hands
    // the step to a different executor, so the `agent_run` edge
    // ($4) the last run left is dropped in the same statement. The
    // SET reads the OLD `assignee_id`, and a holder in `me` (the
    // claimant, or its alias being respelled) keeps the edge: a
    // re-claim is idempotent. Same rule as
    // `agent_runs::claim_changes_holder`, which the route uses for
    // the event it records.
    //
    // AND A READY STEP HELD BY A DISPLACEABLE HOLDER IS FREE TO THIS
    // CLAIM (backlog 5d1c0b7a): $5 is the list the route authorised
    // — the step's declared executor and the caller of a claim made
    // for someone else — compared by exact spelling, as in the
    // in-memory adapter. Such a holder is not `me`, so the CASE
    // above drops its run edge. Never an active step.
    //
    // AND A CLAIMED STEP IS NO LONGER HELD FOR RESOURCES (design 44e1e770
    // C3): $9 is dropped whoever the holder was, as the route's event and
    // the in-memory adapter drop it (`held_for_resources::without`).
    //
    // AND A CLAIMED STEP IS NO LONGER PASSED OVER BY STATION PULLS
    // (review 487bd417 B2, backlog 68d70af5): the path $10.$11, the
    // release record's `pull_refused`, is dropped and the rest of the
    // record kept (`step_release::without_pull_refusal`). Parenthesised:
    // `#-` binds looser than `-`.
    //
    // AND THE STEP NAMES THE STATION REQUEST THAT CLAIMED IT (design
    // 928cb553 D1): $13 holds it, or nothing for a claim by name, and $12
    // is the key a claim by name takes off. Both are
    // `agent_runs::claim_request`'s answer on `before`, the row this
    // transaction already holds locked.
    let request_dropped: &[&str] =
        if crate::agent_runs::claim_request::claim_drops(&before, request) {
            &[crate::agent_runs::claim_request::CLAIM_REQUEST_KEY]
        } else {
            &[]
        };
    let request_stamped = match request {
        Some(request) => serde_json::json!({
            (crate::agent_runs::claim_request::CLAIM_REQUEST_KEY): request
        }),
        None => serde_json::json!({}),
    };
    boss_events::statement_budget::refresh(tx, budget)
        .await
        .map_err(JobsError::Storage)?;
    let row = sqlx::query_as::<_, StepRow>(
        r#"
            WITH me AS (
                SELECT $2::text AS id
                UNION
                SELECT alias FROM actor_aliases WHERE actor_id = $2
            )
            UPDATE steps SET
                assignee_id = $2,
                status = 'active',
                updated_at = $3,
                metadata = CASE
                    WHEN jsonb_typeof(metadata) = 'object'
                    THEN ((metadata #- ARRAY[$10::text, $11::text]) - $9::text - $12::text[] - (CASE
                        WHEN assignee_id IS NULL OR assignee_id NOT IN (SELECT id FROM me)
                        THEN ARRAY[$4::text]
                        ELSE ARRAY[]::text[]
                    END)) || (CASE
                        WHEN metadata ? $6::text AND NOT metadata ? $7::text
                        THEN jsonb_build_object($7::text, $8::jsonb)
                        ELSE '{}'::jsonb
                    END) || $13::jsonb
                    WHEN assignee_id IS NULL OR assignee_id NOT IN (SELECT id FROM me)
                    THEN metadata - $4::text
                    ELSE metadata
                END
            WHERE id = $1
              AND (
                    (status = 'ready' AND (assignee_id IS NULL
                                           OR assignee_id IN (SELECT id FROM me)
                                           OR assignee_id = ANY($5::text[])))
                 OR (status = 'active' AND assignee_id IN (SELECT id FROM me))
              )
            RETURNING id, job_id, kind, title, spec_slug, assignee_id, status, sort_order,
                      blocked_by, sign_offs_required, assurance_required, sign_offs, fields,
                      completed_on, metadata, notes, step_plugin_version, embedded_job,
                      completed_by, completed_at
            "#,
    )
    .bind(*step_id.inner().as_uuid())
    .bind(actor)
    .bind(stamp.timestamp)
    .bind(crate::agent_runs::EDGE_KEY)
    .bind(displaceable)
    .bind(crate::records_before_claim::KEY)
    .bind(crate::records_before_claim::CLAIMED_KEY)
    .bind(serde_json::to_value(stamp.timestamp).unwrap_or_default())
    .bind(crate::held_for_resources::KEY)
    .bind(crate::step_release::KEY)
    .bind(crate::step_release::PULL_REFUSED)
    .bind(request_dropped)
    .bind(request_stamped)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| JobsError::Storage(e.to_string()))?;

    let Some(row) = row else {
        // Lost the race (or the step was never claimable). Read
        // the row in the same tx so the conflict names the truth
        // the claimant collided with.
        boss_events::statement_budget::refresh(tx, budget)
            .await
            .map_err(JobsError::Storage)?;
        let cur: Option<(Option<String>, String)> =
            sqlx::query_as("SELECT assignee_id, status FROM steps WHERE id = $1")
                .bind(*step_id.inner().as_uuid())
                .fetch_optional(&mut **tx)
                .await
                .map_err(|e| JobsError::Storage(e.to_string()))?;
        return match cur {
            None => Err(JobsError::StepNotFound(*step_id)),
            Some((holder, status)) => Err(JobsError::ClaimConflict { holder, status }),
        };
    };
    // A STAMP DIES WHEN THE SHAPE IT SIGNED LEAVES THE STEP (design
    // 87329a13), and the run edge is inside the shape: a claim that
    // dropped it voids every live stamp here, and the invalidation
    // records after the caller's events, as the merge door's does
    // after its STEP_UPDATED (backlog 4174c4a9). A re-claim by the
    // holder moves nothing and voids nothing.
    let mut claimed = row_to_step(row)?;
    let newly_reserved = resource.as_ref().is_some_and(|claim| {
        before.metadata.get(crate::flow_resources::TOKEN_KEY) != Some(&serde_json::json!(claim))
    });
    if let Some(claim) = &resource {
        let metadata = claimed
            .metadata
            .as_object_mut()
            .ok_or_else(|| JobsError::Storage("step metadata is not an object".into()))?;
        metadata.insert(
            crate::flow_resources::TOKEN_KEY.into(),
            serde_json::json!(claim),
        );
        metadata.remove("waiting_on");
        boss_events::statement_budget::refresh(tx, budget)
            .await
            .map_err(JobsError::Storage)?;
        sqlx::query("UPDATE steps SET metadata=$2 WHERE id=$1")
            .bind(*step_id.inner().as_uuid())
            .bind(&claimed.metadata)
            .execute(&mut **tx)
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
    }
    // The urgent pass is written by the claim that takes it, under the
    // feed lock, so the next urgent claim reads it (review a60f68f4 F1).
    if let Some(pass) = feed_pass
        && crate::station_feed::record_pass(&mut claimed, pass)
    {
        boss_events::statement_budget::refresh(tx, budget)
            .await
            .map_err(JobsError::Storage)?;
        sqlx::query("UPDATE steps SET metadata=$2 WHERE id=$1")
            .bind(*step_id.inner().as_uuid())
            .bind(&claimed.metadata)
            .execute(&mut **tx)
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
    }
    boss_events::statement_budget::refresh(tx, budget)
        .await
        .map_err(JobsError::Storage)?;
    preserve_first_records(tx, step_id, &claimed.metadata).await?;
    for event in events
        .iter()
        .filter(|event| event.kind == crate::events::STEP_UPDATED)
    {
        boss_events::statement_budget::refresh(tx, budget)
            .await
            .map_err(JobsError::Storage)?;
        preserve_first_records(
            tx,
            step_id,
            event
                .payload
                .get("metadata")
                .unwrap_or(&serde_json::Value::Null),
        )
        .await?;
    }
    let invalidated = match &shape_before {
        Some(before) => crate::events::void_stamps_if_moved(stamp, before, &mut claimed),
        None => None,
    };
    if invalidated.is_some() {
        boss_events::statement_budget::refresh(tx, budget)
            .await
            .map_err(JobsError::Storage)?;
        write_sign_offs(tx, &claimed).await?;
    }

    let mut facts = crate::flow_resources::claim_state_events(
        events,
        &claimed,
        stamp,
        resource.is_some(),
        intent,
    )?;
    facts.extend(invalidated);
    for event in facts {
        boss_events::outbox::record_event_with_budget_in_tx(tx, &event, budget)
            .await
            .map_err(JobsError::Storage)?;
    }
    if newly_reserved && let Some(claim) = &resource {
        crate::flow_resources_pg::record_reserved(tx, claim, &claimed, stamp, budget).await?;
    }
    Ok(claimed)
}

impl PgJobs {
    async fn translate_packet_impl(
        &self,
        request: &crate::packet_translation::Request,
        command: Option<&crate::packet_translation::command::Command>,
        stamp: &boss_core::publisher::EventStamp,
        prepare_until: tokio::time::Instant,
        markers: &(dyn for<'j> Fn(&'j Job) -> Vec<boss_core::event::Event> + Send + Sync),
    ) -> Result<crate::packet_translation::command::Execution, crate::packet_translation::Error>
    {
        if let Some(command) = command {
            command
                .validate()
                .map_err(crate::packet_translation::Error::NotWritten)?;
        }
        use crate::packet_translation::{self as pt, Decision, Outcome};
        let (tx, prepared) = async {
            let expired = || JobsError::Storage(pt::PREPARATION_EXPIRED.into());
            if tokio::time::Instant::now() >= prepare_until {
                return Err(expired());
            }
            let t = &request.translation;
            if command.is_none() {
                refuse_before_admission(&t.successor,&t.successor_steps,&request.successor_step_events)?;
            }
            let mut tx = tokio::time::timeout_at(prepare_until, self.pool.begin_with(LINK_WRITER_BEGIN))
                .await
                .map_err(|_| expired())?
                .map_err(|e| JobsError::Storage(e.to_string()))?;
            let budget = boss_events::statement_budget::StatementBudget::until(prepare_until);
            let prepared = tokio::time::timeout_at(prepare_until, async {
                // Reconciliation precedes fresh definitions/preparation, but
                // the original deadline also caps the backend SELECT. Dropping
                // only a client timeout left that query in the native queue.
                if let Some(command)=command {
                    budget.refresh(&mut tx).await.map_err(JobsError::Storage)?;
                    if let Some(prior)=translation_receipt_on(&mut *tx,&t.basis.source,&stamp.actor().to_string(),command.idempotency_key).await? {
                        return Ok(if prior.matches(command,&stamp.actor().to_string())? {
                            pt::command::Execution {outcome:Outcome::Replayed,receipt:Some(prior)}
                        } else {Outcome::Refused(pt::Refusal::Changed).into()});
                    }
                    refuse_before_admission(&t.successor,&t.successor_steps,&request.successor_step_events)?;
                }
                budget.refresh(&mut tx).await.map_err(JobsError::Storage)?;
                // Definitions precede the population fence, as native selection does.
                // Pre-lock both pinned rows: admission must not wait on a protocol
                // writer after holding the population that writer may need to count.
                let declarations: Vec<(String, i32, serde_json::Value)> = sqlx::query_as(
                    "SELECT kind, version, metadata_schema FROM workflows \
                     WHERE (kind=$1 AND version=$2) OR (kind=$3 AND version=$4) \
                     ORDER BY kind, version FOR SHARE",
                )
                .bind(&t.basis.workflow_kind)
                .bind(t.basis.workflow_version)
                .bind(&t.successor.kind)
                .bind(t.successor.workflow_version)
                .fetch_all(&mut *tx)
                .await
                .map_err(|e| JobsError::Storage(e.to_string()))?;
                // EXCLUSIVE, not SHARE ROW EXCLUSIVE: it must also wait for a
                // writer's earlier SELECT FOR UPDATE (ROW SHARE), before that
                // writer upgrades to ROW EXCLUSIVE for its UPDATE. Taking a row
                // lock first would deadlock that upgrade. Plain SELECT still runs.
                // The complete population fence also excludes new source steps and
                // admission under the absent successor id; row locks cannot do that.
                budget.refresh(&mut tx).await.map_err(JobsError::Storage)?;
                sqlx::query("LOCK TABLE jobs, steps IN EXCLUSIVE MODE")
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| JobsError::Storage(e.to_string()))?;
                budget.refresh(&mut tx).await.map_err(JobsError::Storage)?;
                let source = job_locked(&mut tx, &t.basis.source, "FOR UPDATE").await?;
                budget.refresh(&mut tx).await.map_err(JobsError::Storage)?;
                if let Some(command) = command {
                    budget.refresh(&mut tx).await.map_err(JobsError::Storage)?;
                    if let Some(prior)=translation_receipt_on(&mut *tx,&t.basis.source,&stamp.actor().to_string(),command.idempotency_key).await? {
                        return Ok(if prior.matches(command, &stamp.actor().to_string())? {
                            pt::command::Execution { outcome: Outcome::Replayed, receipt: Some(prior) }
                        } else { Outcome::Refused(pt::Refusal::Changed).into() });
                    }
                }
                let standing = job_locked(&mut tx, &t.successor.id, "FOR UPDATE").await?;
                budget.refresh(&mut tx).await.map_err(JobsError::Storage)?;
                let rows = sqlx::query_as::<_, VersionedStepRow>(&format!(
                    "{VERSIONED_STEP_SELECT} WHERE job_id=$1 ORDER BY id FOR UPDATE"
                ))
                .bind(*t.basis.source.inner().as_uuid())
                .fetch_all(&mut *tx)
                .await
                .map_err(|e| JobsError::Storage(e.to_string()))?;
                let steps: Vec<(Step, StepVersion)> = rows
                    .into_iter()
                    .map(|r| Ok((row_to_step(r.step)?, StepVersion::new(r.row_version))))
                    .collect::<Result<_, JobsError>>()?;
                let writes = match pt::decide(
                    t,
                    source.as_ref(),
                    &steps,
                    standing.as_ref(),
                    stamp.actor(),
                    stamp.timestamp,
                ) {
                    Decision::Translate(writes) => writes,
                    Decision::Replayed => return Ok(if command.is_some() { Outcome::Refused(pt::Refusal::Changed) } else { Outcome::Replayed }.into()),
                    Decision::Refused(why) => return Ok(Outcome::Refused(why).into()),
                };
                let before = &source
                    .as_ref()
                    .ok_or(JobsError::NotFound(t.basis.source))?
                    .metadata;
                let merged = writes.merged(t);
                crate::metadata_immutability::patch(before, &merged)
                    .map_err(JobsError::ImmutableMetadata)?;
                if let Some((_, _, schema)) = declarations
                    .iter()
                    .find(|(k, v, _)| *k == writes.source.kind && *v == writes.source.workflow_version)
                {
                    crate::metadata_immutability::validate_protocol(
                        schema,
                        before,
                        &writes.source.metadata,
                        None,
                    )
                    .map_err(JobsError::ImmutableMetadata)?;
                }
                let close = crate::packet_budget::close_event(stamp, &writes.source, &merged)
                    .map_err(JobsError::OverBudget)?;
                let mut source_events: Vec<_> = writes.steps.iter().map(|step| stamp.event(
                    crate::events::STEP_UPDATED, crate::events::step_state_payload(step))).collect();
                source_events.push(close);
                source_events.extend(markers(&writes.source));
                let receipt = if let Some(command) = command {
                    let (_, mut all) = crate::port::admission_birth(&t.successor, &t.successor_steps, stamp.timestamp,
                        &request.successor_job_events, &request.successor_step_events)?;
                    all.extend(request.successor_step_events.clone());
                    all.extend(source_events.clone());
                    Some(pt::command::record(command, stamp, &writes, source.as_ref().ok_or(JobsError::NotFound(t.basis.source))?, &steps, &all)?)
                } else { None };
                // Normal admission's per-step ON CONFLICT is a replay convenience,
                // not permission to steal a graph member from another packet.
                let ids: Vec<uuid::Uuid> = t
                    .successor_steps
                    .iter()
                    .map(|s| *s.id.inner().as_uuid())
                    .collect();
                let occupied: bool =
                    {
                    budget.refresh(&mut tx).await.map_err(JobsError::Storage)?;
                    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM steps WHERE id=ANY($1))")
                        .bind(&ids)
                        .fetch_one(&mut *tx)
                        .await
                        .map_err(|e| JobsError::Storage(e.to_string()))?
                    };
                if occupied {
                    return Err(JobsError::Storage(pt::OCCUPIED_SUCCESSOR_STEP.into()));
                }
                budget.refresh(&mut tx).await.map_err(JobsError::Storage)?;
                if admit_graph_in_tx(
                    &mut tx,
                    &t.successor,
                    &t.successor_steps,
                    stamp.timestamp,
                    &request.successor_job_events,
                    &request.successor_step_events,
                )
                .await?
                    != Admission::Admitted
                {
                    return Err(JobsError::Storage(
                        "translation successor appeared under its population fence".into(),
                    ));
                }
                for (step, event) in writes.steps.iter().zip(&source_events) {
                    budget.refresh(&mut tx).await.map_err(JobsError::Storage)?;
                    sqlx::query("UPDATE steps SET status=$2, completed_on=$3, completed_at=$4, completed_by=$5, updated_at=$6 WHERE id=$1")
                        .bind(*step.id.inner().as_uuid()).bind(step_status_str(step.status))
                        .bind(step.completed_on).bind(step.completed_at).bind(step.completed_by.as_ref().map(ToString::to_string))
                        .bind(stamp.timestamp).execute(&mut *tx).await.map_err(|e| JobsError::Storage(e.to_string()))?;
                    budget.refresh(&mut tx).await.map_err(JobsError::Storage)?;
                    boss_events::outbox::record_event_in_tx(
                        &mut tx,
                        event,
                    )
                    .await
                    .map_err(JobsError::Storage)?;
                }
                budget.refresh(&mut tx).await.map_err(JobsError::Storage)?;
                sqlx::query(
                    "UPDATE jobs SET status='closed', closed_on=$2, metadata=$3, updated_at=$4 WHERE id=$1",
                )
                .bind(*writes.source.id.inner().as_uuid())
                .bind(writes.source.closed_on)
                .bind(&writes.source.metadata)
                .bind(stamp.timestamp)
                .execute(&mut *tx)
                .await
                .map_err(|e| JobsError::Storage(e.to_string()))?;
                for event in source_events.iter().skip(writes.steps.len()) {
                    budget.refresh(&mut tx).await.map_err(JobsError::Storage)?;
                    boss_events::outbox::record_event_in_tx(&mut tx, event)
                        .await
                        .map_err(JobsError::Storage)?;
                }
                let original = if let Some((receipt, marker)) = receipt {
                    budget.refresh(&mut tx).await.map_err(JobsError::Storage)?;
                    sqlx::query("INSERT INTO packet_translation_receipts(source_id,actor,command_id,receipt) VALUES($1,$2,$3,$4)")
                        .bind(*t.basis.source.inner().as_uuid()).bind(&receipt.actor).bind(receipt.command.idempotency_key)
                        .bind(serde_json::to_string(&receipt).map_err(|e|JobsError::Storage(e.to_string()))?)
                        .execute(&mut *tx).await.map_err(|e|JobsError::Storage(e.to_string()))?;
                    for event in marker {
                        budget.refresh(&mut tx).await.map_err(JobsError::Storage)?;
                        boss_events::outbox::record_event_in_tx(&mut tx, &event).await.map_err(JobsError::Storage)?;
                    }
                    Some(receipt)
                } else { None };
                // Only preparation is cancellable. COMMIT uncertainty must never be
                // reported as "nothing written" because a caller's timer expired.
                boss_events::statement_budget::release_before_commit(&mut tx)
                    .await.map_err(JobsError::Storage)?;
                Ok(pt::command::Execution { outcome: Outcome::Translated {
                    source: Box::new(writes.source), successor: t.successor.id,
                }, receipt: original })
            }).await.map_err(|_| expired())??;
            if matches!(prepared.outcome, Outcome::Translated { .. })
                && tokio::time::Instant::now() >= prepare_until
            {
                return Err(expired());
            }
            Ok::<_, JobsError>((tx, prepared))
        }
        .await
        .map_err(pt::Error::NotWritten)?;
        if matches!(prepared.outcome, Outcome::Translated { .. }) {
            tx.commit()
                .await
                .map_err(|e| pt::Error::CommitUnknown(JobsError::Storage(e.to_string())))?;
        } else {
            tx.rollback()
                .await
                .map_err(|e| pt::Error::NotWritten(JobsError::Storage(e.to_string())))?;
        }
        Ok(prepared)
    }
}

/// One immutable receipt reader for the public port and both transaction
/// checkpoints. A writing caller installs its original statement budget.
async fn translation_receipt_on<'a>(
    executor: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
    source: &JobId,
    actor: &str,
    command_id: uuid::Uuid,
) -> Result<Option<crate::packet_translation::command::Receipt>, JobsError> {
    let prior:Option<String>=sqlx::query_scalar("SELECT receipt FROM packet_translation_receipts WHERE source_id=$1 AND actor=$2 AND command_id=$3")
        .bind(*source.inner().as_uuid()).bind(actor).bind(command_id).fetch_optional(executor).await.map_err(|e|JobsError::Storage(e.to_string()))?;
    prior
        .map(|text| serde_json::from_str(&text).map_err(|e| JobsError::Storage(e.to_string())))
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_core::primitives::Subject as SubjectTrait;

    #[tokio::test]
    async fn feed_run_read_uses_the_callers_transaction_for_the_header_and_steps() {
        use crate::agent_budget::RUN_KIND;
        use crate::car_release::BUILDING_SLUG;

        let db = boss_testing::TestDb::new().await;
        let jobs = PgJobs::new(db.pool.clone());
        let mut run = Job::new(
            RUN_KIND,
            Subject::new("custom", "feed-snapshot"),
            "Feed snapshot",
            "emp-runner",
            Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 12, 13).unwrap(),
        );
        run.status = JobStatus::Open;
        run.metadata = serde_json::json!({ "profile": "reviewer" });
        jobs.create_job(&run).await.unwrap();
        let mut step = Step::new(run.id, "task", "Building", 0);
        step.spec_slug = Some(BUILDING_SLUG.into());
        jobs.add_step(&step).await.unwrap();
        let extra = Step::new(run.id, "task", "Other step", 1);
        jobs.add_step(&extra).await.unwrap();

        let mut tx = db.pool.begin().await.unwrap();
        sqlx::query("UPDATE jobs SET metadata = $1 WHERE id = $2")
            .bind(serde_json::json!({ "profile": "builder" }))
            .bind(*run.id.inner().as_uuid())
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("UPDATE steps SET spec_slug = $1 WHERE id = $2")
            .bind(BUILDING_SLUG)
            .bind(*extra.id.inner().as_uuid())
            .execute(&mut *tx)
            .await
            .unwrap();

        let outside = jobs.open_feed_runs().await.unwrap();
        assert_eq!(outside.len(), 1);
        assert_eq!(outside[0].profile.as_deref(), Some("reviewer"));
        assert_eq!(outside[0].building.len(), 1);

        let inside = open_feed_runs_on(&mut *tx).await.unwrap();
        assert_eq!(inside.len(), 1);
        assert_eq!(inside[0].id, run.id);
        assert_eq!(inside[0].profile.as_deref(), Some("builder"));
        assert_eq!(inside[0].building.len(), 2);
        tx.rollback().await.unwrap();
    }

    /// The writers car of design 67f17da0 (backlog 9ca42fe5): every
    /// write stores the NUMBER, and the legacy word column beside it
    /// holds the word at or below it, which its CHECK of the four admits.
    /// It refused a priority between the consts until 2026-12-11.
    #[test]
    fn a_priority_between_the_words_is_stored_as_its_number() {
        assert_eq!(priority_str(Priority::Urgent), "urgent");
        let high = Priority::try_from(650).expect("in range");
        assert_eq!(priority_str(high), "standard");
        assert_eq!(priority_number(high), 650);
        for p in [
            Priority::Emergency,
            Priority::Urgent,
            Priority::Standard,
            Priority::Scheduled,
        ] {
            assert_eq!(i32::from(priority_number(p)), i32::from(p.number()));
        }
        // The list filter and the read go through the number (car
        // 2b-2b-2c): any number in range reads back as itself.
        assert_eq!(priority_filter(Priority::Scheduled), 100);
        assert_eq!(priority_filter(high), 650);
        for p in [Priority::Emergency, Priority::Standard, high] {
            assert_eq!(parse_priority(priority_filter(p)), p, "{p}");
        }
        assert_eq!(parse_priority(0).number(), 0);
        assert_eq!(parse_priority(1000).number(), 1000);
    }

    #[tokio::test]
    async fn serving_native_selection_keeps_the_reset_urls() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused/fixture")
            .unwrap();
        let jobs = PgJobs::with_urls(
            pool,
            "postgres://reset-target".into(),
            "nats://reset-target".into(),
        );
        assert_eq!(jobs.db_url.as_deref(), Some("postgres://reset-target"));
        assert_eq!(jobs.nats_url.as_deref(), Some("nats://reset-target"));
        assert!(
            jobs.native_selection_requires_ingress(),
            "serving composition must configure its native store"
        );
    }

    /// For every canonical kind, subject_parts(parse_subject(k, v))
    /// round-trips to the same (k, v) strings. This is the DB
    /// round-trip property expressed at the boundary functions,
    /// without needing a live Postgres connection.
    #[test]
    fn closed_kind_write_read_round_trip() {
        for (kind, ref_id) in [
            ("system", "SYS-001"),
            ("account", "prac-42"),
            ("purchase_order", "po-2026-0101"),
            ("campaign", "cmp-spring-26"),
            ("employee", "emp-001"),
            ("vendor", "ven-oem-coherent"),
        ] {
            let subject = parse_subject(kind, ref_id);
            let (out_kind, out_ref) = subject_parts(&subject);
            assert_eq!(out_kind, kind, "closed kind {kind:?} round-trip");
            assert_eq!(out_ref, ref_id, "closed kind {kind:?} ref_id round-trip");
        }
    }

    #[test]
    fn custom_kind_is_preserved_across_round_trip() {
        // Wave 7c preservation: a user-defined custom_kind survives
        // write → read → re-write with the real string intact.
        let subject = parse_subject("dose-review", "dr-2026-042");
        assert_eq!(SubjectTrait::kind(&subject), "dose-review");
        assert_eq!(SubjectTrait::id(&subject), "dr-2026-042");

        let (out_kind, out_ref) = subject_parts(&subject);
        assert_eq!(out_kind, "dose-review");
        assert_eq!(out_ref, "dr-2026-042");
    }
}
