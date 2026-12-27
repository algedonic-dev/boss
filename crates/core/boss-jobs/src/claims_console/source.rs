//! Incremental owning-service adapter. It reads immutable audit prefixes,
//! never current workflow/job rows and never a second claim authority.
use super::*;

pub(super) fn selected_kinds() -> Vec<&'static str> {
    crate::flow_resources::FACT_KINDS
        .iter()
        .copied()
        .chain([
            crate::events::JOB_CREATED,
            crate::events::JOB_UPDATED,
            crate::events::JOB_CLOSED_OVER_BOUND,
            crate::events::STEP_CREATED,
            crate::events::STEP_UPDATED,
            crate::events::STATION_CLAIMED,
            crate::events::STATION_SELECTION_EVIDENCE,
        ])
        .collect()
}

/// The top-level payload keys a selected fact keeps on its way into the
/// projection; every other key is cut in SQL before the fact is read.
/// A `jobs.pool.published` payload is the whole serialized `PoolSpec`,
/// and the console serves that declaration back as the pool, so a pool
/// field missing here is silently absent on `/api/claims`: `station`
/// was, and `disk:ci-workspaces` v3 read "not yet bound" on the floor
/// while its published fact named forge-ci (backlog 6a146fbf,
/// 2026-11-06). The pin below holds every `PoolSpec` key to this list.
pub(super) const PAYLOAD_KEYS: &[&str] = &[
    "id",
    "step_id",
    "job_id",
    "status",
    "assignee_id",
    "metadata",
    "name",
    "version",
    "unit",
    "kind",
    "capacity",
    "reclaimer",
    "department",
    "created_at",
    // The rest of a pool's declaration (backlog 6a146fbf). No other
    // selected kind carries these at the top level: a station claim's
    // station rides inside `receipt_json`, a lease's inside `obligation`.
    "station",
    "reclaimer_kind",
    // The models a robot pool meters (backlog af5dd547).
    "models",
    "roster",
    "program",
    "return_verifier",
    "identity_pin_unenforced",
    // A pool's shape — capacity, stock or rate (T5 of design 4b27a65a,
    // backlog 3f58c823).
    "shape",
    // Where a pool's capacity number comes from (T5, backlog 84f570a1).
    "capacity_from",
    "draws",
    "subscription_weekly_usage",
    "provider_grant",
    "api_credit_balance",
    // The station that keeps a pool (backlog 42cd9a83).
    "keeper",
    "claim",
    "step",
    "reason",
    "cause_event_id",
    "receipt_json",
    "binding",
    "stock_obligations",
    "obligation",
    "evidence",
    "observed_at",
    "_actor",
    "receipt",
    "receipt_manifest",
    "claim_event_id",
    "request_id",
    "index",
    "text",
    "opened_at",
    // The station the per-step claim door records on its own fact
    // (backlog 2682c418). Absent here, the fold never saw it and every
    // robot claim read `not-recorded` in production while every
    // in-memory test passed (971a6190).
    crate::events::CLAIM_STATION_KEY,
    crate::events::CLAIM_STATION_ID_KEY,
    crate::events::STATION_RESOLUTION_KEY,
    crate::events::STATION_RESOLUTION_REASON_KEY,
    // The executor kind the same door records beside it (backlog
    // 3ff2ef60). Absent here until station tree T1 (050284c2), so every
    // claim read `derived-from-id` on the console though its fact said
    // which kind it was.
    crate::events::EXECUTOR_KIND_KEY,
    crate::events::BUILDING_CLAIM_RUN_KEY,
    // A lease renewed by its run's progress (design 4b7a304d D1): the fold
    // reads both as required instants. Absent here, the first renewal
    // folded as nulls and stopped the console for good (review 7d105f3f
    // F1); the pin below holds every key the renewal fact writes.
    "progress_at",
    "lease_until",
];

/// How many retention passes one turn of the updater runs before it reads its
/// source again. A pass deletes at most 1,024 rows, so a standing backlog
/// drains at up to 8,192 rows a turn — a turn is 5 s once caught up, so
/// about 5.9 million rows an hour — while `/api/claims` stays current.
const PASSES_A_TURN: usize = 8;
const TURN: std::time::Duration = std::time::Duration::from_secs(5);
/// Two minutes, no longer: a refused pass still runs every other rule, and
/// 1,024 rows in two minutes is more than the estate records in them (about
/// one fact a second on 2026-12-14), so one refused rule cannot let the rest
/// pile up behind its pause.
const LONGEST_RETENTION_PAUSE: std::time::Duration = std::time::Duration::from_secs(120);

/// When the updater may try retention again. A refused pass was retried 5 s
/// later for good (backlog b8622460: 80 refusals in ten minutes, each
/// spending up to its whole 2 s budget), so each refusal in a row doubles
/// the pause, to two minutes. One pass that is not refused ends it.
#[derive(Default)]
struct RetentionPace {
    refusals: u32,
    not_before: Option<tokio::time::Instant>,
}
impl RetentionPace {
    fn due(&self, now: tokio::time::Instant) -> bool {
        self.not_before.is_none_or(|at| now >= at)
    }
    fn held(&mut self) {
        *self = Self::default();
    }
    fn refused(&mut self, now: tokio::time::Instant) -> std::time::Duration {
        self.refusals = self.refusals.saturating_add(1);
        let pause = TURN
            .saturating_mul(1 << self.refusals.min(10))
            .min(LONGEST_RETENTION_PAUSE);
        self.not_before = Some(now + pause);
        pause
    }
}

pub async fn run(
    history: std::sync::Arc<dyn ClaimsHistory>,
    pool: sqlx::PgPool,
    clock: std::sync::Arc<dyn boss_clock_client::ClockClient>,
    mut cancel: tokio::sync::watch::Receiver<bool>,
) {
    let mut pace = RetentionPace::default();
    loop {
        if *cancel.borrow() {
            break;
        }
        let immediate = match advance_native(
            history.as_ref(),
            &pool,
            boss_events::projection_tail::MAX_FACTS,
            clock.as_ref(),
        )
        .await
        {
            Ok((through, head)) => {
                if pace.due(tokio::time::Instant::now()) {
                    let passes = Some(PASSES_A_TURN);
                    match maintain(history.as_ref(), clock.as_ref(), Some(&cancel), passes).await {
                        Ok(true) => pace.held(),
                        Ok(false) => break,
                        Err(error) => {
                            let pause = pace.refused(tokio::time::Instant::now());
                            tracing::warn!(%error,refusals=pace.refusals,retry_in_s=pause.as_secs(),"claims history retention pass refused");
                        }
                    }
                }
                // Retention answers for itself above and on the head row;
                // a source that is behind goes on catching up either way.
                through != head
            }
            Err(error) => {
                tracing::warn!(%error,"claims history source prefix unavailable");
                false
            }
        };
        if immediate {
            tokio::task::yield_now().await;
            continue;
        }
        tokio::select! {
            changed=cancel.changed()=>{if changed.is_err() || *cancel.borrow() {break}},
            _=tokio::time::sleep(TURN)=>{},
        }
    }
}

// Catch-up and rebuild share the SAME maintenance boundary. Expired derived
// prefixes cannot accumulate until the end of a long initial replay. Every
// pass keeps its own1024-row bound and each rule in it its own 2s; shutdown
// is checked between passes. `passes` ends a turn with a backlog standing;
// a rebuild passes none and drains it. False means the caller was canceled.
async fn maintain(
    history: &dyn ClaimsHistory,
    clock: &dyn boss_clock_client::ClockClient,
    cancel: Option<&tokio::sync::watch::Receiver<bool>>,
    passes: Option<usize>,
) -> Result<bool, ClaimsError> {
    let mut ran = 0;
    loop {
        if cancel.is_some_and(|c| *c.borrow()) {
            return Ok(false);
        }
        let cursor = history.cursor().await?;
        if history.prune(cursor, clock.now().await.now, 1024).await? < 1024 {
            return Ok(true);
        }
        ran += 1;
        if passes.is_some_and(|most| ran >= most) {
            return Ok(true);
        }
        tokio::task::yield_now().await;
    }
}

pub async fn rebuild_native(pool: &sqlx::PgPool) -> Result<(), ClaimsError> {
    rebuild(&PgClaimsHistory::new(pool.clone()), pool).await
}

/// [`rebuild_native`] over a history the fixture built
/// ([`PgClaimsHistory::for_fixture`]), so the rebuild spends the fixture's
/// statement budget rather than a second adapter's production one
/// (backlog 21217d8a).
#[cfg(feature = "test-support")]
pub async fn rebuild_native_with(
    history: &PgClaimsHistory,
    pool: &sqlx::PgPool,
) -> Result<(), ClaimsError> {
    rebuild(history, pool).await
}

async fn rebuild(history: &PgClaimsHistory, pool: &sqlx::PgPool) -> Result<(), ClaimsError> {
    let clock = boss_clock_client::WallClockClient;
    let mut lock = pool
        .begin()
        .await
        .map_err(|e| ClaimsError::Unavailable(e.to_string()))?;
    let result = async {
        sqlx::query("SET LOCAL lock_timeout='2s'")
            .execute(&mut *lock)
            .await
            .map_err(|e| ClaimsError::Unavailable(e.to_string()))?;
        // Serializes only two rebuilders of this new derived projection.
        // Producers and ordinary claims do not take this key.
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(boss_core::rebuild::lock_key("claims-console"))
            .execute(&mut *lock)
            .await
            .map_err(|e| ClaimsError::Unavailable(e.to_string()))?;
        let cursor = history.cursor().await?;
        history.begin_rebuild(cursor).await?;
        let mut target = None;
        loop {
            let (through, head) = advance_native(
                history,
                pool,
                boss_events::projection_tail::MAX_FACTS,
                &clock,
            )
            .await?;
            maintain(history, &clock, None, None).await?;
            let target = *target.get_or_insert(head);
            if through >= target {
                break;
            }
            tokio::task::yield_now().await;
        }
        Ok(())
    }
    .await;
    match result {
        Ok(()) => lock.commit().await.map_err(|e| {
            ClaimsError::Unavailable(format!(
                "rebuild completion acknowledgement unavailable: {e}"
            ))
        }),
        Err(error) => match lock.rollback().await {
            Ok(()) => Err(error),
            Err(rollback) => Err(ClaimsError::Unavailable(format!(
                "{error}; rebuild-lock rollback acknowledgement: {rollback}"
            ))),
        },
    }
}

pub async fn advance_native_once(
    history: &dyn ClaimsHistory,
    pool: &sqlx::PgPool,
    limit: i64,
) -> Result<bool, ClaimsError> {
    let (through, head) =
        advance_native(history, pool, limit, &boss_clock_client::WallClockClient).await?;
    Ok(through == head)
}
async fn advance_native(
    history: &dyn ClaimsHistory,
    pool: &sqlx::PgPool,
    limit: i64,
    clock: &dyn boss_clock_client::ClockClient,
) -> Result<(i64, i64), ClaimsError> {
    let expected = history.cursor().await?;
    let tail = boss_events::projection_tail::read(
        pool,
        expected.through,
        limit,
        boss_events::projection_tail::Selection {
            source: "jobs",
            kinds: &selected_kinds(),
            payload_keys: PAYLOAD_KEYS,
            metadata_keys: &["waiting_on", "resource_claim", crate::agent_runs::EDGE_KEY],
            witness_keys: &["claim", "resource_claim", "reclaimer"],
            // Each chunk is held twice below: in its own fact, and in the
            // receipt `reconstruct` assembles onto the claim.
            doubled_kinds: &[crate::events::STATION_SELECTION_EVIDENCE],
        },
        boss_events::statement_budget::StatementBudget::until(history.source_deadline()),
    )
    .await;
    let tail = match tail {
        Ok(tail) => tail,
        Err(error) => {
            let acknowledgement = history.source_failed(expected, clock.now().await.now).await;
            return Err(ClaimsError::Unavailable(format!(
                "audit prefix unavailable: {error}; failure observation acknowledgement: {acknowledgement:?}"
            )));
        }
    };
    let progress = (tail.through, tail.observed_head);
    let result = async {
        let observation = SourceObservation {
            audit_head: tail.observed_head,
            observed_at: tail.observed_at,
        };
        // Exact producer artifacts, not current receipt rows. The tail's existing
        // byte/row bounds and complete original-group boundary still apply.
        let artifacts = tail
            .facts
            .iter()
            .filter(|fact| fact.source == "jobs")
            .map(|fact| {
                Ok(boss_events::replay::ReplayEvent {
                    raw_payload: Some(fact.payload.clone()),
                    audit_id: fact.seq,
                    event_id: fact.event_id,
                    kind: fact.kind.clone(),
                    ts: fact.event_at,
                    payload: serde_json::from_str(&fact.payload).map_err(|e| {
                        ClaimsError::Unavailable(format!("station artifact JSON: {e}"))
                    })?,
                })
            })
            .collect::<Result<Vec<_>, ClaimsError>>()?;
        let artifacts = crate::selection_evidence::reconstruct(&artifacts)
            .map_err(|e| ClaimsError::Unavailable(format!("station artifact: {e}")))?;
        for event in artifacts
            .iter()
            .filter(|event| event.kind == crate::events::STATION_CLAIMED)
        {
            let receipt = event.payload["receipt_json"].as_str().ok_or_else(|| {
                ClaimsError::Unavailable("station artifact lacks exact receipt JSON".into())
            })?;
            crate::state_receipt::station_claim(event, receipt)
                .map_err(|e| ClaimsError::Unavailable(format!("station original receipt: {e}")))?;
        }
        let receipts = artifacts
            .into_iter()
            .filter(|event| event.kind == crate::events::STATION_CLAIMED)
            .map(|event| (event.event_id, event.payload))
            .collect::<std::collections::HashMap<_, _>>();
        let batch = HistoryBatch {
            through: tail.through,
            through_at: tail.through_at,
            facts: tail
                .facts
                .into_iter()
                .map(|e| {
                    Ok(SequencedFact {
                        seq: e.seq,
                        recorded_at: e.recorded_at,
                        event_id: e.event_id,
                        event_at: e.event_at,
                        source: e.source,
                        kind: e.kind,
                        payload: match receipts.get(&e.event_id) {
                            Some(payload) => serde_json::to_string(payload).map_err(|e| {
                                ClaimsError::Unavailable(format!("station artifact encoding: {e}"))
                            })?,
                            None => e.payload,
                        },
                        original_group: e.original_group,
                    })
                })
                .collect::<Result<Vec<_>, ClaimsError>>()?,
        };
        history.advance(expected, &batch, observation).await?;
        Ok::<(), ClaimsError>(())
    }
    .await;
    match result {
        Ok(()) => Ok(progress),
        Err(error) => match history.source_failed(expected, clock.now().await.now).await {
            Ok(()) => Err(error),
            Err(acknowledgement) => Err(ClaimsError::Unavailable(format!(
                "{error}; failure observation acknowledgement: {acknowledgement}"
            ))),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{PAYLOAD_KEYS, RetentionPace};
    use crate::pools::{
        ApiCreditBalance, ApiCreditBalanceSource, PoolCapacity, PoolKind, PoolSpec, ProviderGrant,
        RosterDeclaration, SubscriptionWeeklyUsage,
    };

    /// Backlog b8622460: refusals in a row wait longer each time, to two
    /// minutes, and one pass that holds ends the wait.
    #[test]
    fn a_refused_retention_pass_waits_longer_each_time_until_one_holds() {
        let now = tokio::time::Instant::now();
        let mut pace = RetentionPace::default();
        assert!(pace.due(now), "the first pass runs at once");
        let mut pauses = Vec::new();
        for _ in 0..40 {
            let pause = pace.refused(now);
            assert!(!pace.due(now + pause - std::time::Duration::from_millis(1)));
            assert!(pace.due(now + pause));
            pauses.push(pause.as_secs());
        }
        assert_eq!(pauses[..8], [10, 20, 40, 80, 120, 120, 120, 120]);
        assert_eq!(pauses.last(), Some(&120));
        pace.held();
        assert!(pace.due(now));
        assert_eq!(pace.refused(now).as_secs(), 10);
    }

    /// Backlog 6a146fbf: every key a published pool can carry survives the
    /// selection, so the console serves the declaration that was published.
    /// The literal names every field, so a new `PoolSpec` field does not
    /// compile here until its author has answered for its key.
    #[test]
    fn every_key_a_published_pool_carries_survives_the_projection() {
        let spec = PoolSpec {
            name: "disk:ci-workspaces".into(),
            version: 4,
            status: crate::registry::WorkflowStatus::Active,
            unit: "GiB".into(),
            kind: PoolKind::Stock,
            shape: Some(crate::pools::PoolShape::Stock),
            capacity: PoolCapacity::Unknown {},
            roster: Some(RosterDeclaration {
                eligibility: vec![],
                basis: None,
                unknown_reason: Some("unread".into()),
            }),
            reclaimer: Some("infra/forge/reap-dead-ci-jobs.sh".into()),
            reclaimer_kind: Some("maintenance-reap-ci-jobs".into()),
            program: Some("infra/forge/program.sh".into()),
            return_verifier: Some("infra/forge/verify.sh".into()),
            identity_pin_unenforced: Some("pin".into()),
            department: Some("it".into()),
            station: Some("forge-ci".into()),
            keeper: Some("operations".into()),
            models: vec!["opus-5-5".into()],
            draws: vec!["agent-claude".into()],
            subscription_weekly_usage: Some(SubscriptionWeeklyUsage {
                used_percent: 52.25,
                resets_at: chrono::DateTime::UNIX_EPOCH + chrono::TimeDelta::days(4),
                read_at: chrono::DateTime::UNIX_EPOCH,
            }),
            provider_grant: Some(ProviderGrant {
                account: "account:anthropic:claude-a".into(),
                basis: "a plan".into(),
                granted_at: chrono::DateTime::UNIX_EPOCH,
                expires_at: chrono::DateTime::UNIX_EPOCH + chrono::TimeDelta::days(7),
                evidence: "a billing page".into(),
            }),
            api_credit_balance: Some(ApiCreditBalance {
                remaining: 120.into(),
                expires_at: chrono::DateTime::UNIX_EPOCH + chrono::TimeDelta::days(7),
                read_at: chrono::DateTime::UNIX_EPOCH,
                source: ApiCreditBalanceSource::RecordedUsage,
            }),
            capacity_from: Some("the agents registry".into()),
            created_at: chrono::Utc::now(),
        };
        let wire = serde_json::to_value(&spec).expect("a pool serializes");
        let dropped: Vec<&String> = wire
            .as_object()
            .expect("a pool is an object")
            .keys()
            .filter(|key| !PAYLOAD_KEYS.contains(&key.as_str()))
            .collect();
        assert!(
            dropped.is_empty(),
            "the claims projection drops these published pool keys: {dropped:?}"
        );
    }

    /// Station tree T1 (backlog 050284c2): THE CLAIM RECORDS THE KIND, and
    /// the console reads what it recorded. The per-step claim door (which
    /// claim-next also goes through) writes `_executor_kind` and `_station`
    /// on its own `jobs.step.updated` fact, and this list cuts every other
    /// key in SQL before the fold sees it. `_station` was cut until
    /// 971a6190. `_executor_kind` was still cut on 2026-11-06: claim
    /// 67b5cd9b's fact held `"_executor_kind":"robot"`, and `/api/claims`
    /// read it `derived-from-id`, as it read 93 of 95 open claims that
    /// evening. Every key the door adds to its fact is held here.
    #[test]
    fn every_key_the_claim_door_adds_to_its_fact_survives_the_projection() {
        let dropped: Vec<&str> = [
            crate::events::EXECUTOR_KIND_KEY,
            crate::events::BUILDING_CLAIM_RUN_KEY,
            crate::events::CLAIM_STATION_KEY,
            crate::events::CLAIM_STATION_ID_KEY,
            crate::events::STATION_RESOLUTION_KEY,
            crate::events::STATION_RESOLUTION_REASON_KEY,
        ]
        .into_iter()
        .filter(|key| !PAYLOAD_KEYS.contains(key))
        .collect();
        assert!(
            dropped.is_empty(),
            "the claims projection cuts these keys the claim door records: {dropped:?}"
        );
    }

    /// Review 7d105f3f F1: every key the lease sweep writes on a
    /// `jobs.step.resource_lease_renewed` fact survives the projection.
    /// The list is the sweep's own, so a key added there answers here.
    #[test]
    fn every_key_a_lease_renewal_writes_survives_the_projection() {
        let dropped: Vec<&str> = crate::resource_leases::RENEWAL_KEYS
            .iter()
            .copied()
            .filter(|key| !PAYLOAD_KEYS.contains(key))
            .collect();
        assert!(
            dropped.is_empty(),
            "the claims projection cuts these keys a lease renewal records: {dropped:?}"
        );
    }
}
