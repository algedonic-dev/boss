//! The log half of a refusing gate's clean window, read from
//! `audit_log` (design 21946380, backlog b0787727): the Postgres
//! adapter of [`GateEvidenceLog`]. `InMemoryGateEvidence` is the
//! double; `the_adapters_agree_on_the_gate_evidence_log_pg.rs` holds
//! the two to one statement.
//!
//! WHY THE AUDIT LOG. The facts arrive through each service's outbox
//! and the relay, exactly as every other fact does, so this read is a
//! projection of the system of record and nothing else: any reader, at
//! any time, rebuilds the same window from it (determinism), and a
//! process restart — every train — loses nothing it held.

use async_trait::async_trait;
use boss_core::event::Event;
use boss_core::gate_evidence::{Fact, FactReadBound, Gate, GateEvidenceLog, MAX_WINDOW_FACTS};
use chrono::{DateTime, Utc};
use futures::TryStreamExt;
use sqlx::PgPool;
use uuid::Uuid;

pub struct PgGateEvidence {
    pool: PgPool,
}

impl PgGateEvidence {
    pub fn new(pool: PgPool) -> Self {
        PgGateEvidence { pool }
    }
}

type Row = (Uuid, DateTime<Utc>, String, String, serde_json::Value);

/// Each service's newest start before the window, and the service it
/// names. The newest is picked over the narrow keys alone, so the sort
/// holds no payload, and only the starts it picks are read whole. Their
/// ids are an array, not a join: the planner has no idea how few services
/// there are, and beside a join it may walk the whole log to match them.
///
/// It reads every start the gate ever stated. A service whose last start
/// is old, or a start naming a service its source is not, is part of the
/// answer and can keep a window from reading clean; no index holds the
/// service, so nothing cheaper proves there is none (backlog 2eb199a1).
const OPENING_STARTS: &str = "SELECT payload->>'service', event_id, timestamp, source, kind, payload \
       FROM audit_log \
      WHERE id = ANY(ARRAY( \
            SELECT DISTINCT ON (payload->>'service') id FROM audit_log \
             WHERE kind = $1 AND timestamp < $2 \
             ORDER BY payload->>'service', timestamp DESC, event_id DESC))";

/// The gate's facts from `$2`, the oldest opening start (or the window's
/// own start when nothing opened it): those inside the window, and before
/// it only the ones of their own service's opening epoch.
const FACTS_SINCE_THE_OPENING: &str = "SELECT e.event_id, e.timestamp, e.source, e.kind, e.payload \
       FROM audit_log e \
      WHERE e.kind = ANY($1) AND e.timestamp >= $2 \
        AND (e.timestamp >= $3 \
             OR (e.kind <> $4 \
                 AND EXISTS (SELECT 1 FROM unnest($5::text[], $6::timestamptz[]) o(service, began) \
                              WHERE o.service IS NOT DISTINCT FROM (e.payload->>'service') \
                                AND e.timestamp >= o.began))) \
      LIMIT $7";

#[async_trait]
impl GateEvidenceLog for PgGateEvidence {
    async fn facts(&self, gate: Gate, from: DateTime<Utc>) -> Result<Vec<Event>, String> {
        let failed =
            |e: sqlx::Error| format!("reading {} facts from audit_log: {e}", gate.prefix());
        // TWO STATEMENTS, ONE SNAPSHOT (backlog 2eb199a1). As one
        // statement the opening epochs' facts were every fact the gate
        // ever stated, compared one by one with the starts: the planner
        // could not know that the oldest opening start is minutes before
        // the window. On a log of the live one's shape that was 54,662 of
        // the 63,874 pages a two-hour read touched, and the hourly alarm
        // gave the cold read up after 4 s, three hours running. Read
        // first, the starts bound the second statement by time. The
        // snapshot keeps the two one read: a start the relay lands
        // between them is in both or in neither.
        let mut tx = self.pool.begin().await.map_err(failed)?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await
            .map_err(failed)?;

        // Neither statement is cached: after five runs Postgres may keep
        // one plan for any instant, which cannot see how the instant
        // divides the log. On that same log it walked the whole time
        // index for the starts, 19,895 pages where these take 8,515.
        //
        // One bound over both, so their sum is refused where one
        // statement's rows were.
        let mut bound = FactReadBound::default();
        let mut out = Vec::new();
        let began = gate.kind(Fact::RecordingBegan);
        let mut services: Vec<Option<String>> = Vec::new();
        let mut starts: Vec<DateTime<Utc>> = Vec::new();
        {
            let mut rows = sqlx::query_as::<
                _,
                (
                    Option<String>,
                    Uuid,
                    DateTime<Utc>,
                    String,
                    String,
                    serde_json::Value,
                ),
            >(OPENING_STARTS)
            .bind(&began)
            .bind(from)
            .persistent(false)
            .fetch(&mut *tx);
            while let Some((service, id, timestamp, source, kind, payload)) =
                rows.try_next().await.map_err(failed)?
            {
                services.push(service);
                starts.push(timestamp);
                keep(&mut bound, &mut out, (id, timestamp, source, kind, payload))?;
            }
        }
        let since = starts.iter().copied().fold(from, DateTime::min);
        {
            let mut rows = sqlx::query_as::<_, Row>(FACTS_SINCE_THE_OPENING)
                .bind(gate.kinds())
                .bind(since)
                .bind(from)
                .bind(&began)
                .bind(services)
                .bind(starts)
                .bind((MAX_WINDOW_FACTS + 1) as i64)
                .persistent(false)
                .fetch(&mut *tx);
            while let Some(row) = rows.try_next().await.map_err(failed)? {
                keep(&mut bound, &mut out, row)?;
            }
        }
        tx.commit().await.map_err(failed)?;
        // The order, then the event id in byte order (uuid's own order in
        // Postgres is its bytes), is the double's, so a tie has one
        // answer everywhere.
        out.sort_by_key(|e| (e.timestamp, e.id));
        Ok(out)
    }
}

/// Count one row against the read's bound, then hold it.
fn keep(bound: &mut FactReadBound, out: &mut Vec<Event>, row: Row) -> Result<(), String> {
    let (id, timestamp, source, kind, payload) = row;
    let event = Event {
        id,
        timestamp,
        source,
        kind,
        payload,
    };
    bound.observe(&event)?;
    out.push(event);
    Ok(())
}
