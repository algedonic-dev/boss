//! Postgres adapter for `CadenceRepository`.
//!
//! The four statements moved here verbatim from the conductor's
//! private pool (`boss-cli/src/cadence.rs`), which is the whole point
//! of the module: the conductor used to reach a database directly, and
//! on 2026-08-13 it reached a DIFFERENT one than the operator was
//! reading, so the registry said `min_dock_depth = 4` while the
//! running loop enforced 8. One door means one answer.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};

use super::port::{CadenceError, CadenceRegistry, CadenceRepository};
use super::types::{CadenceRuleRow, CadenceRuleSpec, FiringOutcome, LastFiring, NewFiring};
use crate::registry::WorkflowStatus;

pub struct PgCadence {
    pool: PgPool,
}

impl PgCadence {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn storage(e: sqlx::Error) -> CadenceError {
    CadenceError::Storage(e.to_string())
}

/// The rule columns, ONCE, for every SELECT on the table. EVERY COLUMN
/// A BASIS NEEDS MUST BE HERE. The calendar basis (202608282135) added
/// `cadence`, `anchor_date` and `business_calendar`; the conductor's
/// own SELECT was not widened when they landed, and the loop skipped
/// protocol-retro-daily on every tick — the rule was in the table and
/// visible over the API the whole time. An unserved column is a rule
/// the loop cannot read, and (since the bundle seed reads the same
/// list) a column the equality pin cannot compare.
const RULE_COLUMNS: &str = "name, verb, basis, every_minutes, at_times, min_dock_depth, \
     cooldown_minutes, cadence, anchor_date, business_calendar";

fn rule_of(row: &PgRow) -> Result<CadenceRuleRow, CadenceError> {
    Ok(CadenceRuleRow {
        name: row.try_get("name").map_err(storage)?,
        verb: row.try_get("verb").map_err(storage)?,
        basis: row.try_get("basis").map_err(storage)?,
        every_minutes: row.try_get("every_minutes").map_err(storage)?,
        at_times: row.try_get("at_times").map_err(storage)?,
        min_dock_depth: row.try_get("min_dock_depth").map_err(storage)?,
        cooldown_minutes: row.try_get("cooldown_minutes").map_err(storage)?,
        cadence: row.try_get("cadence").map_err(storage)?,
        anchor_date: row.try_get("anchor_date").map_err(storage)?,
        business_calendar: row.try_get("business_calendar").map_err(storage)?,
    })
}

/// One page of a rule's firings, newest first.
///
/// Postgres cannot tell how many rows carry a key inside `detail` and
/// supposes one (backlog aad6c5db). Asked beside the ORDER BY, that made
/// it take the rule's whole history, unpack every `detail` and sort what
/// was left, to return fifty rows. Two things keep it to the page:
///
/// - THE KEY IS ASKED OUTSIDE THE ORDERED ROWS, and `OFFSET 0` keeps it
///   there, so a `detail` is unpacked only when its turn comes. The
///   cursor is asked inside, so a later page starts where the last ended.
/// - THE KEY IS ASKED IN A `CASE`, whose share Postgres supposes to be
///   half. While it supposed one row it still read and sorted the whole
///   history to find it, without unpacking: 10 ms for 19000 firings where
///   this takes 0.3. Expecting a full page, it walks
///   `cadence_firings_rule_recency` and stops at the LIMIT.
///
/// A KEY THAT FEWER ROWS CARRY THAN THE PAGE HOLDS STILL WALKS EVERY
/// ROW, as it always has: nothing else can say there is no more. `?`
/// comes first so that such a row is unpacked once.
///
/// The outer query has no ORDER BY of its own: with one, Postgres plans
/// the inner rows as if all of them were wanted. One scan of an ordered
/// subquery hands its rows on in order, and the supervision reader
/// refuses a page that is not (`gate_queue_observation`).
const FIRING_HISTORY: &str = "SELECT firing_id, rule_name, verb, basis, fired_at, detail FROM ( \
       SELECT firing_id, rule_name, verb, basis, fired_at, detail FROM cadence_firings \
       WHERE rule_name = $1 \
         AND ($2::timestamptz IS NULL \
              OR (fired_at, firing_id COLLATE \"C\") < ($2, $3::text COLLATE \"C\")) \
       ORDER BY fired_at DESC, firing_id COLLATE \"C\" DESC OFFSET 0) AS newest_first \
     WHERE $5::text IS NULL \
        OR CASE WHEN detail->'observations' ? $5 \
                THEN jsonb_typeof(detail->'observations') = 'object' ELSE false END \
     LIMIT $4";

#[async_trait]
impl CadenceRepository for PgCadence {
    async fn firing_history(
        &self,
        rule: &str,
        observation_key: Option<&str>,
        before: Option<(DateTime<Utc>, String)>,
        limit: usize,
    ) -> Result<Vec<NewFiring>, CadenceError> {
        if !(1..=500).contains(&limit) {
            return Err(CadenceError::BadRequest(
                "history limit must be between 1 and 500".into(),
            ));
        }
        let rows = sqlx::query(FIRING_HISTORY)
            .bind(rule)
            .bind(before.as_ref().map(|c| c.0))
            .bind(before.as_ref().map(|c| &c.1))
            .bind(i64::try_from(limit).map_err(|e| CadenceError::BadRequest(e.to_string()))?)
            .bind(observation_key)
            .fetch_all(&self.pool)
            .await
            .map_err(storage)?;
        rows.iter()
            .map(|row| {
                Ok(NewFiring {
                    firing_id: row.try_get("firing_id").map_err(storage)?,
                    rule_name: row.try_get("rule_name").map_err(storage)?,
                    verb: row.try_get("verb").map_err(storage)?,
                    basis: row.try_get("basis").map_err(storage)?,
                    fired_at: row.try_get("fired_at").map_err(storage)?,
                    detail: row.try_get("detail").map_err(storage)?,
                })
            })
            .collect()
    }
    async fn active_rules(&self) -> Result<Vec<CadenceRuleRow>, CadenceError> {
        // "Name-ordered" is BYTE order (`COLLATE "C"`): the database's
        // locale ignores `-` at first level, so `suite-ab` served before
        // `suite-a-z` here and after it in memory — the defect the
        // Workflow, credentials, station and department registries'
        // suites found the same way (backlog be459ab9, found by the
        // adapters-agree suite).
        let rows = sqlx::query(&format!(
            "SELECT {RULE_COLUMNS} FROM cadence_rules WHERE status = 'active' \
             ORDER BY name COLLATE \"C\""
        ))
        .fetch_all(&self.pool)
        .await
        .map_err(storage)?;
        rows.iter().map(rule_of).collect()
    }

    async fn last_firing(&self, rule: &str) -> Result<Option<LastFiring>, CadenceError> {
        // `rc` is merged into `detail` by record_outcome rather than held in
        // a column of its own, so it is read back out of the JSON here. A
        // firing with no outcome yet has no `rc` key and reads as NULL —
        // which is the "still in flight" case evaluation must distinguish
        // from a failure.
        // The board's decision rides in `detail` beside `rc` (backlog
        // 96f02540), read back through the one reader of the key.
        let row = sqlx::query(
            "SELECT firing_id, fired_at, (detail->>'rc')::int AS rc, detail FROM cadence_firings \
             WHERE rule_name = $1 ORDER BY fired_at DESC LIMIT 1",
        )
        .bind(rule)
        .fetch_optional(&self.pool)
        .await
        .map_err(storage)?;

        match row {
            None => Ok(None),
            Some(r) => Ok(Some(LastFiring {
                firing_id: r.try_get("firing_id").map_err(storage)?,
                fired_at: r.try_get("fired_at").map_err(storage)?,
                rc: r.try_get("rc").map_err(storage)?,
                observations: r
                    .try_get::<serde_json::Value, _>("detail")
                    .map_err(storage)?
                    .get("observations")
                    .and_then(serde_json::Value::as_object)
                    .cloned(),
                board_decision: crate::board_decision::BoardDecision::of_detail(
                    &r.try_get::<serde_json::Value, _>("detail")
                        .map_err(storage)?,
                ),
            })),
        }
    }

    async fn claim_firing(&self, new: &NewFiring) -> Result<bool, CadenceError> {
        // A JSON-null detail was stored as jsonb `null`, and
        // `record_outcome`'s `detail || $2` then built an ARRAY, so the rc
        // read back as "no outcome yet" for ever (backlog be459ab9, found
        // by the adapters-agree suite). `claim_detail` lands `{}` instead
        // and refuses a non-object — the rule the double applies too.
        let detail = super::types::claim_detail(&new.detail).map_err(CadenceError::BadRequest)?;
        let fired_at: DateTime<Utc> = new.fired_at;
        let res = sqlx::query(
            "INSERT INTO cadence_firings (firing_id, rule_name, verb, basis, fired_at, detail) \
             VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (firing_id) DO NOTHING",
        )
        .bind(&new.firing_id)
        .bind(&new.rule_name)
        .bind(&new.verb)
        .bind(&new.basis)
        // boss-clock time, bound by the caller — never the DB wallclock.
        .bind(fired_at)
        .bind(&detail)
        .execute(&self.pool)
        .await
        .map_err(storage)?;

        Ok(res.rows_affected() == 1)
    }

    async fn record_outcome(
        &self,
        firing_id: &str,
        outcome: &FiringOutcome,
    ) -> Result<(), CadenceError> {
        sqlx::query("UPDATE cadence_firings SET detail = (detail - 'observations') || $2 WHERE firing_id = $1")
            .bind(firing_id)
            .bind(outcome.detail_patch())
            .execute(&self.pool)
            .await
            .map_err(storage)?;
        Ok(())
    }
}

#[async_trait]
impl CadenceRegistry for PgCadence {
    async fn live_versions(&self, name: &str) -> Result<Vec<CadenceRuleSpec>, CadenceError> {
        let rows = sqlx::query(&format!(
            "SELECT version, status, created_at, {RULE_COLUMNS} \
             FROM cadence_rules WHERE name = $1 ORDER BY version"
        ))
        .bind(name)
        .fetch_all(&self.pool)
        .await
        .map_err(storage)?;
        rows.iter()
            .map(|row| {
                let status: String = row.try_get("status").map_err(storage)?;
                Ok(CadenceRuleSpec {
                    version: row.try_get("version").map_err(storage)?,
                    status: status.parse().map_err(CadenceError::Storage)?,
                    row: rule_of(row)?,
                    created_at: row.try_get("created_at").map_err(storage)?,
                })
            })
            .collect()
    }

    async fn lineage_names(&self) -> Result<Vec<String>, CadenceError> {
        sqlx::query_scalar(
            "SELECT name FROM cadence_rules GROUP BY name ORDER BY name COLLATE \"C\"",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(storage)
    }

    async fn publish_declared(
        &self,
        mut spec: CadenceRuleSpec,
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
    ) -> Result<CadenceRuleSpec, CadenceError> {
        // The table's CHECKs, judged before the transaction so a row they
        // refuse is the 400 it is over either adapter, naming the column,
        // rather than a 500 naming a constraint (backlog be459ab9).
        super::types::check_rule(&spec.row).map_err(CadenceError::BadRequest)?;
        let mut tx = self.pool.begin().await.map_err(storage)?;

        // THE FLOOR, inside the write: the newest version the lineage
        // holds, any status, read after every other declared write of
        // the name has committed or waits behind this one
        // (`crate::declared_version`). It was `MAX(version)` over rows
        // locked `FOR UPDATE` in one statement, which waited on the live
        // row and re-read it alone — a `v5` the other writer INSERTED
        // was outside that snapshot, so an overtaken `v4` passed and
        // retired it (backlog 4541d511,
        // `pg_an_older_publish_waiting_on_a_newer_one_is_refused`).
        let newest = crate::declared_version::lock_and_read_newest(
            &mut tx,
            "cadence_rules",
            "name",
            spec.name(),
        )
        .await
        .map_err(storage)?;
        if spec.version <= newest {
            return Err(CadenceError::Conflict(crate::declared_version::not_above(
                spec.name(),
                spec.version,
                newest,
            )));
        }

        // RETIRE BY NAME, THEN INSERT — the safe supersede idiom
        // 202609032030 established after a version-keyed retire missed
        // the live row and a depth change silently never took.
        // `cadence_rules_one_active_per_name` is a plain partial unique
        // index, enforced per statement, so the order is load-bearing.
        sqlx::query(
            "UPDATE cadence_rules SET status = 'retired' WHERE name = $1 AND status = 'active'",
        )
        .bind(spec.name())
        .execute(&mut *tx)
        .await
        .map_err(storage)?;

        spec.status = WorkflowStatus::Active;
        spec.created_at = now;
        let r = &spec.row;
        sqlx::query(&format!(
            "INSERT INTO cadence_rules (version, status, created_at, {RULE_COLUMNS}) \
             VALUES ($1, 'active', $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)"
        ))
        .bind(spec.version)
        .bind(spec.created_at)
        .bind(&r.name)
        .bind(&r.verb)
        .bind(&r.basis)
        .bind(r.every_minutes)
        .bind(&r.at_times)
        .bind(r.min_dock_depth)
        .bind(r.cooldown_minutes)
        .bind(&r.cadence)
        .bind(r.anchor_date)
        .bind(&r.business_calendar)
        .execute(&mut *tx)
        .await
        .map_err(storage)?;

        // The row and its fact commit or roll back together (the
        // stations posture): staged on the outbox, moved to audit_log
        // and the bus by boss-event-relay.
        let event =
            crate::events::cadence_registry_event(crate::events::CADENCE_PUBLISHED, actor, &spec);
        boss_events::outbox::record_event_in_tx(&mut tx, &event)
            .await
            .map_err(CadenceError::Storage)?;

        tx.commit().await.map_err(storage)?;
        Ok(spec)
    }

    async fn retire(
        &self,
        name: &str,
        actor: &boss_core::actor::ActorId,
        _now: DateTime<Utc>,
    ) -> Result<Option<CadenceRuleSpec>, CadenceError> {
        let mut tx = self.pool.begin().await.map_err(storage)?;

        // Read the active row first — the event payload is the retired
        // row, and the nothing-active path must write and record
        // nothing. At most one row is active per name
        // (`cadence_rules_one_active_per_name`), so this is the row.
        let active = sqlx::query(&format!(
            "SELECT version, status, created_at, {RULE_COLUMNS} \
             FROM cadence_rules WHERE name = $1 AND status = 'active' FOR UPDATE"
        ))
        .bind(name)
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?;
        let Some(row) = active else {
            return Ok(None);
        };
        let mut spec = CadenceRuleSpec {
            version: row.try_get("version").map_err(storage)?,
            status: WorkflowStatus::Active,
            row: rule_of(&row)?,
            created_at: row.try_get("created_at").map_err(storage)?,
        };

        sqlx::query(
            "UPDATE cadence_rules SET status = 'retired' WHERE name = $1 AND status = 'active'",
        )
        .bind(name)
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
        spec.status = WorkflowStatus::Retired;

        let event =
            crate::events::cadence_registry_event(crate::events::CADENCE_RETIRED, actor, &spec);
        boss_events::outbox::record_event_in_tx(&mut tx, &event)
            .await
            .map_err(CadenceError::Storage)?;

        tx.commit().await.map_err(storage)?;
        Ok(Some(spec))
    }
}
