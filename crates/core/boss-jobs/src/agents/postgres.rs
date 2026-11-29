//! Postgres adapter for `AgentsRegistry`: one primary-key read on
//! `actor_aliases` per request that carries an identity (the table is
//! a handful of rows and the lookup is indexed; if the door's cost ever
//! shows up, a short TTL cache in front of this adapter is the fix, not
//! a wider read), the roster read, and the tenant batch (backlog
//! f56155f0): one transaction — an insert-if-absent on `agents` that
//! KEEPS a held row and names what it differs on (design e187198f: the
//! instance is the truth), or under `mode=take` an UPDATE of the
//! declared columns where the row differs (the rule of 09887242, now
//! by decision only), and an insert-if-absent (take: upsert) on
//! `actor_aliases` that lands each declared alias under the declared
//! id — so a refused row lands nothing and a declaration lands whole.

use std::collections::BTreeMap;

use async_trait::async_trait;
use boss_core::event::Event;
use boss_core::publish::PublishMode;
use boss_core::publisher::EventStamp;
use sqlx::PgPool;

use super::automations::{
    AutomationActor, AutomationsSeedOutcome, RecordedTier, TierRecord, TierRevoke, classify,
    validate_all,
};
use super::port::{
    AgentsError, AgentsRegistry, automation_declared_event, automation_placed_event,
    automation_tier_recorded_event, automation_tier_revoked_event, declared_event, updated_event,
};
use super::types::{AgentInput, AgentRow, AgentsBatchOutcome, KeptRow, SeatOutcome, UpdatedRow};

pub struct PgAgents {
    pool: PgPool,
}

impl PgAgents {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub(crate) async fn selection_rows_budgeted_in(
        conn: &mut sqlx::PgConnection,
        budget: Option<boss_events::statement_budget::StatementBudget>,
    ) -> Result<(Vec<AgentRow>, Vec<AutomationActor>), AgentsError> {
        boss_events::statement_budget::refresh(conn, budget)
            .await
            .map_err(AgentsError::Storage)?;
        let rows: Vec<AgentDbRow> = sqlx::query_as(&format!("{SELECT} ORDER BY id COLLATE \"C\""))
            .fetch_all(&mut *conn)
            .await
            .map_err(storage)?;
        boss_events::statement_budget::refresh(conn, budget)
            .await
            .map_err(AgentsError::Storage)?;
        let aliases = aliases_by_actor(&mut *conn).await?;
        boss_events::statement_budget::refresh(conn, budget)
            .await
            .map_err(AgentsError::Storage)?;
        let automations: Vec<AutomationDbRow> =
            sqlx::query_as(&format!("{SELECT_AUTOMATIONS} ORDER BY id COLLATE \"C\""))
                .fetch_all(&mut *conn)
                .await
                .map_err(storage)?;
        Ok((
            rows.into_iter().map(|row| to_row(row, &aliases)).collect(),
            to_automations(automations)?,
        ))
    }
}

fn storage(e: sqlx::Error) -> AgentsError {
    AgentsError::Storage(e.to_string())
}

/// The rate-card FK (`agents.default_model REFERENCES agent_rate_card`)
/// refusing a model, told apart from every other failure so the door
/// can name the model.
fn insert_error(e: sqlx::Error, model: &str) -> AgentsError {
    let is_model_fk = e.as_database_error().is_some_and(|d| {
        d.code().as_deref() == Some("23503") && d.message().contains("default_model")
    });
    if is_model_fk {
        AgentsError::Unpriced(model.to_string())
    } else {
        storage(e)
    }
}

#[derive(sqlx::FromRow)]
struct AgentDbRow {
    factory_rotation: bool,
    id: String,
    display_name: String,
    default_model: String,
    model_class: Option<String>,
    role: Option<String>,
    department: Option<String>,
    hourly_budget_usd_micros: Option<i64>,
    max_concurrent_runs: Option<i32>,
    stations: Vec<String>,
}

/// Every alias grouped under its actor, sorted in BYTE order.
///
/// `COLLATE "C"` here, in `row_in_tx` and in `list`: a bare `ORDER BY`
/// sorts by the database's locale, which ignores `-` at first level, so
/// `ab@…` sorted before `a-z@…` here and after it in memory, and the
/// order a listing answered depended on the server it ran against
/// (backlog be459ab9, found by the adapters-agree suite).
async fn aliases_by_actor<'e, E>(exec: E) -> Result<BTreeMap<String, Vec<String>>, AgentsError>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    let pairs: Vec<(String, String)> = sqlx::query_as(
        "SELECT actor_id, alias FROM actor_aliases ORDER BY actor_id, alias COLLATE \"C\"",
    )
    .fetch_all(exec)
    .await
    .map_err(storage)?;
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (actor, alias) in pairs {
        out.entry(actor).or_default().push(alias);
    }
    Ok(out)
}

fn to_row(r: AgentDbRow, aliases: &BTreeMap<String, Vec<String>>) -> AgentRow {
    AgentRow {
        factory_rotation: r.factory_rotation,
        aliases: aliases.get(&r.id).cloned().unwrap_or_default(),
        id: r.id,
        display_name: r.display_name,
        default_model: r.default_model,
        model_class: r.model_class,
        role: r.role,
        department: r.department,
        hourly_budget_usd_micros: r.hourly_budget_usd_micros,
        max_concurrent_runs: r.max_concurrent_runs,
        stations: r.stations,
    }
}

const SELECT: &str = "SELECT factory_rotation, id, display_name, default_model, model_class, role, \
                      department, hourly_budget_usd_micros, max_concurrent_runs, stations \
                      FROM agents";

/// One agent's row with its aliases (`None` when the registry does
/// not hold the id), read inside the batch's transaction so the
/// writes just made are seen.
pub(crate) async fn row_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: &str,
) -> Result<Option<AgentRow>, AgentsError> {
    let row: Option<AgentDbRow> = sqlx::query_as(&format!("{SELECT} WHERE id = $1"))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(storage)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let aliases: Vec<String> = sqlx::query_scalar(
        "SELECT alias FROM actor_aliases WHERE actor_id = $1 ORDER BY alias COLLATE \"C\"",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await
    .map_err(storage)?;
    let by_actor = BTreeMap::from([(id.to_string(), aliases)]);
    Ok(Some(to_row(row, &by_actor)))
}

#[async_trait]
impl AgentsRegistry for PgAgents {
    async fn resolve_login(&self, login: &str) -> Result<Option<String>, AgentsError> {
        sqlx::query_scalar("SELECT actor_id FROM actor_aliases WHERE alias = $1")
            .bind(login)
            .fetch_optional(&self.pool)
            .await
            .map_err(storage)
    }

    async fn list(&self) -> Result<Vec<AgentRow>, AgentsError> {
        let rows: Vec<AgentDbRow> = sqlx::query_as(&format!("{SELECT} ORDER BY id COLLATE \"C\""))
            .fetch_all(&self.pool)
            .await
            .map_err(storage)?;
        let aliases = aliases_by_actor(&self.pool).await?;
        Ok(rows.into_iter().map(|r| to_row(r, &aliases)).collect())
    }

    async fn publish(
        &self,
        declared: &[AgentInput],
        mode: PublishMode,
        stamp: &EventStamp,
    ) -> Result<AgentsBatchOutcome, AgentsError> {
        let mut tx = self.pool.begin().await.map_err(storage)?;
        let mut inserted = 0usize;
        let mut updated = Vec::new();
        let mut kept = Vec::new();
        let mut unchanged = 0usize;
        for a in declared {
            // What the registry held before this declaration, so the
            // outcome can say what moved — read first, inside the
            // transaction.
            let before = row_in_tx(&mut tx, &a.id).await?;
            // The declaration is the whole row (AgentInput is the
            // table's columns). Under take a held row takes every
            // declared column (the WHERE keeps an identical
            // declaration from touching the row at all); under the
            // default it is left exactly as the instance holds it —
            // the instance is the truth (design e187198f).
            let on_conflict = if mode.is_take() {
                "ON CONFLICT (id) DO UPDATE SET \
                   display_name = EXCLUDED.display_name, \
                   default_model = EXCLUDED.default_model, \
                   role = EXCLUDED.role, \
                   department = EXCLUDED.department, \
                   factory_rotation = COALESCE($8, agents.factory_rotation), \
                   hourly_budget_usd_micros = EXCLUDED.hourly_budget_usd_micros, \
                   max_concurrent_runs = EXCLUDED.max_concurrent_runs, \
                   model_class = EXCLUDED.model_class, \
                   stations = COALESCE($10, agents.stations) \
                 WHERE (agents.display_name, agents.default_model, agents.role, \
                        agents.department, agents.hourly_budget_usd_micros, \
                        agents.max_concurrent_runs, agents.factory_rotation, \
                        agents.model_class, agents.stations) \
                       IS DISTINCT FROM \
                       (EXCLUDED.display_name, EXCLUDED.default_model, EXCLUDED.role, \
                        EXCLUDED.department, EXCLUDED.hourly_budget_usd_micros, \
                        EXCLUDED.max_concurrent_runs, COALESCE($8, agents.factory_rotation), \
                        EXCLUDED.model_class, COALESCE($10, agents.stations))"
            } else {
                "ON CONFLICT (id) DO NOTHING"
            };
            // `stations` is COALESCEd like `factory_rotation`: a
            // declaration that names no seats keeps the held ones, and a
            // new row seats nobody (design 506e0a1c car 1).
            sqlx::query(&format!(
                "INSERT INTO agents \
                 (id, display_name, default_model, role, department, \
                  hourly_budget_usd_micros, max_concurrent_runs, factory_rotation, model_class, \
                  stations) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, COALESCE($8, true), $9, \
                         COALESCE($10::text[], '{{}}'::text[])) {on_conflict}"
            ))
            .bind(&a.id)
            .bind(&a.display_name)
            .bind(&a.default_model)
            .bind(&a.role)
            .bind(&a.department)
            .bind(a.hourly_budget_usd_micros)
            .bind(a.max_concurrent_runs)
            .bind(a.factory_rotation)
            .bind(&a.model_class)
            .bind(&a.stations)
            .execute(&mut *tx)
            .await
            .map_err(|e| insert_error(e, &a.default_model))?;
            // A declared alias signs as the declared id: landed when
            // nobody holds it (an alias is its own row, inserted if
            // absent), moved only under take when another agent does;
            // an alias the tenant does not declare is not touched.
            let alias_on_conflict = if mode.is_take() {
                "ON CONFLICT (alias) DO UPDATE SET actor_id = EXCLUDED.actor_id \
                 WHERE actor_aliases.actor_id <> EXCLUDED.actor_id"
            } else {
                "ON CONFLICT (alias) DO NOTHING"
            };
            for alias in &a.aliases {
                sqlx::query(&format!(
                    "INSERT INTO actor_aliases (alias, actor_id) VALUES ($1, $2) \
                     {alias_on_conflict}"
                ))
                .bind(alias)
                .bind(&a.id)
                .execute(&mut *tx)
                .await
                .map_err(storage)?;
            }
            let Some(before) = before else {
                // The fact rides the insert's transaction (backlog
                // d9409039): a row that lands stages its
                // `agent.declared` on the outbox here, so the row and
                // the fact commit or roll back together.
                boss_events::outbox::record_event_in_tx(&mut tx, &declared_event(stamp, a)?)
                    .await
                    .map_err(AgentsError::Storage)?;
                inserted += 1;
                continue;
            };
            let after = row_in_tx(&mut tx, &a.id)
                .await?
                .ok_or_else(|| AgentsError::Storage(format!("{} vanished mid-batch", a.id)))?;
            let changes = before.changes_to(&after);
            let changed = !changes.is_empty();
            if changed {
                boss_events::outbox::record_event_in_tx(
                    &mut tx,
                    &updated_event(stamp, &after, &changes)?,
                )
                .await
                .map_err(AgentsError::Storage)?;
                updated.push(UpdatedRow {
                    id: a.id.clone(),
                    changes,
                });
            }
            // What the row STILL differs on after the write: empty
            // under take, the kept fields under the default — named,
            // never silent.
            let differs = after.differs_from(a);
            if !differs.is_empty() {
                kept.push(KeptRow {
                    id: a.id.clone(),
                    differs,
                });
            } else if !changed {
                unchanged += 1;
            }
        }
        tx.commit().await.map_err(storage)?;
        Ok(AgentsBatchOutcome {
            received: declared.len(),
            inserted,
            updated,
            kept,
            unchanged,
            // The batch door names these from the registry read back.
            no_model_class: Vec::new(),
        })
    }

    async fn seat(
        &self,
        id: &str,
        expected: &[String],
        stations: &[String],
        stamp: &EventStamp,
    ) -> Result<SeatOutcome, AgentsError> {
        let mut tx = self.pool.begin().await.map_err(storage)?;
        // Hold the row for the compare AND the write (backlog cdbebc22;
        // review 1a49c3a7 finding 1). A concurrent seat edit waits here,
        // then reads the seats this one committed, so it is refused as
        // stale rather than overwriting them; a concurrent take of other
        // columns is never undone, because only `stations` is written.
        let held: Option<Vec<String>> =
            sqlx::query_scalar("SELECT stations FROM agents WHERE id = $1 FOR UPDATE")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(storage)?;
        let Some(held) = held else {
            return Ok(SeatOutcome::NotHeld);
        };
        if held != expected {
            return Ok(SeatOutcome::Stale { held });
        }
        let before = row_in_tx(&mut tx, id)
            .await?
            .ok_or_else(|| AgentsError::Storage(format!("{id} vanished mid-seat")))?;
        sqlx::query(
            "UPDATE agents SET stations = $2 WHERE id = $1 AND stations IS DISTINCT FROM $2",
        )
        .bind(id)
        .bind(stations)
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
        let after = row_in_tx(&mut tx, id)
            .await?
            .ok_or_else(|| AgentsError::Storage(format!("{id} vanished mid-seat")))?;
        let changes = before.changes_to(&after);
        if !changes.is_empty() {
            boss_events::outbox::record_event_in_tx(
                &mut tx,
                &updated_event(stamp, &after, &changes)?,
            )
            .await
            .map_err(AgentsError::Storage)?;
        }
        tx.commit().await.map_err(storage)?;
        Ok(SeatOutcome::Seated {
            before: Box::new(before),
            after: Box::new(after),
            changes,
        })
    }

    async fn list_automations(&self) -> Result<Vec<AutomationActor>, AgentsError> {
        let rows: Vec<AutomationDbRow> =
            sqlx::query_as(&format!("{SELECT_AUTOMATIONS} ORDER BY id COLLATE \"C\""))
                .fetch_all(&self.pool)
                .await
                .map_err(storage)?;
        to_automations(rows)
    }

    async fn declare_automations(
        &self,
        declared: &[AutomationActor],
        stamp: &EventStamp,
    ) -> Result<AutomationsSeedOutcome, AgentsError> {
        validate_all(declared).map_err(AgentsError::Storage)?;
        let mut tx = self.pool.begin().await.map_err(storage)?;
        // What the registry held, read inside the transaction, so the
        // outcome names what this run found rather than what a racing
        // seed left.
        let held: Vec<AutomationDbRow> = sqlx::query_as(SELECT_AUTOMATIONS)
            .fetch_all(&mut *tx)
            .await
            .map_err(storage)?;
        let held = to_automations(held)?;
        let mut outcome = classify(&held, declared);
        let absent = std::mem::take(&mut outcome.inserted);
        for d in declared.iter().filter(|d| absent.contains(&d.id)) {
            // DO NOTHING, never DO UPDATE: the instance is the truth
            // (design e187198f). A seed racing another seed lands the
            // row once; only the run whose INSERT landed records it,
            // and the other counts the row as present.
            let landed = sqlx::query(
                "INSERT INTO automation_actors (id, role, description, signs_for, access_tier, station) \
                 VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (id) DO NOTHING",
            )
            .bind(&d.id)
            .bind(&d.role)
            .bind(&d.description)
            .bind(&d.signs_for)
            .bind(d.access_tier.map(RecordedTier::as_str))
            .bind(&d.station)
            .execute(&mut *tx)
            .await
            .map_err(storage)?
            .rows_affected();
            if landed == 1 {
                boss_events::outbox::record_event_in_tx(
                    &mut tx,
                    &automation_declared_event(stamp, d)?,
                )
                .await
                .map_err(AgentsError::Storage)?;
                outcome.inserted.push(d.id.clone());
            } else {
                outcome.present.push(d.id.clone());
            }
        }
        // PLACEMENT, the one field the seed brings into agreement on a
        // held row (backlog 096a4354; `placement_differs` says why). The
        // UPDATE is guarded on the row still standing elsewhere, so a
        // racing seed places it once, and only the run whose UPDATE
        // landed records the fact; `from` is read in the statement, not
        // from the classify above.
        let placing = std::mem::take(&mut outcome.placed);
        for d in declared.iter().filter(|d| placing.contains(&d.id)) {
            let Some(station) = d.station.as_deref() else {
                continue;
            };
            let moved: Option<(Option<String>,)> = sqlx::query_as(
                "UPDATE automation_actors AS a SET station = $2 \
                 FROM (SELECT id, station FROM automation_actors WHERE id = $1 FOR UPDATE) AS before \
                 WHERE a.id = before.id AND a.station IS DISTINCT FROM $2 \
                 RETURNING before.station",
            )
            .bind(&d.id)
            .bind(station)
            .fetch_optional(&mut *tx)
            .await
            .map_err(storage)?;
            if let Some((from,)) = moved {
                boss_events::outbox::record_event_in_tx(
                    &mut tx,
                    &automation_placed_event(stamp, &d.id, from.as_deref(), station),
                )
                .await
                .map_err(AgentsError::Storage)?;
                outcome.placed.push(d.id.clone());
            }
        }
        tx.commit().await.map_err(storage)?;
        Ok(outcome)
    }

    async fn revoke_automation_tier(
        &self,
        id: &str,
        why: &str,
        stamp: &EventStamp,
    ) -> Result<TierRevoke, AgentsError> {
        let mut tx = self.pool.begin().await.map_err(storage)?;
        // Hold the row for the read AND the write (the seat door's shape,
        // backlog fdc9901d): a concurrent revoke waits here, then reads
        // no tier and is refused as a no-op, so two revokes leave one
        // fact. A refusal returns before any write and the dropped
        // transaction rolls back.
        let held: Option<AutomationDbRow> =
            sqlx::query_as(&format!("{SELECT_AUTOMATIONS} WHERE id = $1 FOR UPDATE"))
                .bind(id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(storage)?;
        let Some(held) = held else {
            return Ok(TierRevoke::NotHeld);
        };
        let before = AutomationActor::try_from(held)?;
        let Some(old) = before.access_tier else {
            return Ok(TierRevoke::NoTier);
        };
        // One column, conditional on the tier read under the lock, and
        // the row read back by the write itself (design 308ccde1). The
        // only other writer of the column is the seed's insert above;
        // the tree-wide pin names any third.
        let after: Option<AutomationDbRow> = sqlx::query_as(
            "UPDATE automation_actors SET access_tier = NULL WHERE id = $1 AND access_tier = $2 \
             RETURNING id, role, description, signs_for, access_tier, station",
        )
        .bind(id)
        .bind(old.as_str())
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?;
        let Some(after) = after else {
            return Err(AgentsError::Storage(format!(
                "{id} no longer recorded access_tier {} under its own row lock; nothing was \
                 written",
                old.as_str()
            )));
        };
        let after = AutomationActor::try_from(after)?;
        boss_events::outbox::record_event_in_tx(
            &mut tx,
            &automation_tier_revoked_event(stamp, id, old, why),
        )
        .await
        .map_err(AgentsError::Storage)?;
        tx.commit().await.map_err(storage)?;
        Ok(TierRevoke::Revoked {
            old,
            before: Box::new(before),
            after: Box::new(after),
        })
    }

    async fn record_automation_tier(
        &self,
        id: &str,
        new: RecordedTier,
        approval: uuid::Uuid,
        approvers: &[String],
        why: &str,
        stamp: &EventStamp,
    ) -> Result<TierRecord, AgentsError> {
        use super::tier_approval::{APPROVE_STEP, ApproveStep, TierApproval, judge};
        let mut tx = self.pool.begin().await.map_err(storage)?;
        // The row first, then the approval, each held to the commit
        // (design 308ccde1 Q1): a concurrent record of the same row waits
        // on the row, and an edit or void of the approve step waits on
        // the step, so what is judged is what is written. A refusal
        // returns before any write; the dropped transaction rolls back.
        let held: Option<AutomationDbRow> =
            sqlx::query_as(&format!("{SELECT_AUTOMATIONS} WHERE id = $1 FOR UPDATE"))
                .bind(id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(storage)?;
        let Some(held) = held else {
            return Ok(TierRecord::NotHeld);
        };
        let before = AutomationActor::try_from(held)?;
        if let Some(old) = before.access_tier {
            return Ok(TierRecord::AlreadyRecorded(old));
        }
        let job: Option<(String, String)> =
            sqlx::query_as("SELECT kind, status FROM jobs WHERE id = $1")
                .bind(approval)
                .fetch_optional(&mut *tx)
                .await
                .map_err(storage)?;
        let Some((kind, status)) = job else {
            return Ok(TierRecord::NotApproved(format!(
                "approval {approval} names no packet"
            )));
        };
        type StepRow = (
            String,
            String,
            Option<String>,
            serde_json::Value,
            serde_json::Value,
            serde_json::Value,
        );
        let step: Option<StepRow> = sqlx::query_as(
            "SELECT title, status, assurance_required, sign_offs_required, sign_offs, metadata \
             FROM steps WHERE job_id = $1 AND spec_slug = $2 ORDER BY sort_order LIMIT 1 \
             FOR UPDATE",
        )
        .bind(approval)
        .bind(APPROVE_STEP)
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?;
        let approve = step.map(
            |(title, status, assurance_required, required, sign_offs, metadata)| ApproveStep {
                title,
                status,
                assurance_required,
                sign_offs_required: required
                    .as_array()
                    .map(|r| {
                        r.iter()
                            .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_string))
                            .collect()
                    })
                    .unwrap_or_default(),
                sign_offs,
                metadata,
            },
        );
        let packet = TierApproval {
            id: approval,
            kind,
            status,
            approve,
        };
        let approved_by = match judge(&packet, id, None, new, approvers) {
            Ok(by) => by,
            Err(why) => return Ok(TierRecord::NotApproved(why)),
        };
        // SPENT ONCE: the approval's id is the key, so a second record
        // naming it — even after a revoke put the row back at the plan's
        // old tier — conflicts here and writes nothing.
        let spent: Option<uuid::Uuid> = sqlx::query_scalar(
            "INSERT INTO automation_tier_approvals (approval, automation_id, new_tier, why) \
             VALUES ($1, $2, $3, $4) ON CONFLICT (approval) DO NOTHING RETURNING approval",
        )
        .bind(approval)
        .bind(id)
        .bind(new.as_str())
        .bind(why)
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?;
        if spent.is_none() {
            let on: Option<String> = sqlx::query_scalar(
                "SELECT automation_id FROM automation_tier_approvals WHERE approval = $1",
            )
            .bind(approval)
            .fetch_optional(&mut *tx)
            .await
            .map_err(storage)?;
            return Ok(TierRecord::Spent {
                on: on.unwrap_or_else(|| "an earlier record".to_string()),
            });
        }
        // One column, only while the row still records no tier, and the
        // row read back by the write itself. The pin
        // `only_the_seed_and_the_tier_door_write_an_automation_tier`
        // holds this as the one statement that puts a tier ON a held row.
        let after: Option<AutomationDbRow> = sqlx::query_as(
            "UPDATE automation_actors SET access_tier = $2 WHERE id = $1 AND access_tier IS NULL \
             RETURNING id, role, description, signs_for, access_tier, station",
        )
        .bind(id)
        .bind(new.as_str())
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?;
        let Some(after) = after else {
            return Err(AgentsError::Storage(format!(
                "{id} recorded a tier under its own row lock; nothing was written"
            )));
        };
        let after = AutomationActor::try_from(after)?;
        boss_events::outbox::record_event_in_tx(
            &mut tx,
            &automation_tier_recorded_event(stamp, id, new, approval, &approved_by, why),
        )
        .await
        .map_err(AgentsError::Storage)?;
        tx.commit().await.map_err(storage)?;
        Ok(TierRecord::Recorded {
            new,
            approved_by,
            before: Box::new(before),
            after: Box::new(after),
        })
    }

    async fn count_unresolved_login(&self, event: &Event) -> Result<(), AgentsError> {
        // The count is the fact and no row moves with it, so the
        // transaction holds the outbox row alone (backlog 2e45840a,
        // design ad9519bc part d): committed here, it is delivered by
        // the relay whether or not the bus is up right now.
        let mut tx = self.pool.begin().await.map_err(storage)?;
        boss_events::outbox::record_event_in_tx(&mut tx, event)
            .await
            .map_err(AgentsError::Storage)?;
        tx.commit().await.map_err(storage)
    }
}

const SELECT_AUTOMATIONS: &str =
    "SELECT id, role, description, signs_for, access_tier, station FROM automation_actors";

#[derive(sqlx::FromRow)]
struct AutomationDbRow {
    id: String,
    role: String,
    description: String,
    signs_for: Option<String>,
    access_tier: Option<String>,
    station: Option<String>,
}

impl TryFrom<AutomationDbRow> for AutomationActor {
    type Error = AgentsError;

    /// A tier this build cannot name is refused, never read as no tier
    /// (backlog f21804d8): the column's CHECK admits only `auditor`, so
    /// another value is a schema this adapter does not know.
    fn try_from(r: AutomationDbRow) -> Result<Self, AgentsError> {
        let access_tier = match r.access_tier.as_deref() {
            None => None,
            Some(text) => Some(RecordedTier::parse(text).ok_or_else(|| {
                AgentsError::Storage(format!(
                    "automation_actors row {} records access_tier {text:?}, which this build \
                     does not know; refusing the registry read rather than dropping it",
                    r.id
                ))
            })?),
        };
        Ok(AutomationActor {
            id: r.id,
            role: r.role,
            description: r.description,
            signs_for: r.signs_for,
            access_tier,
            station: r.station,
        })
    }
}

fn to_automations(rows: Vec<AutomationDbRow>) -> Result<Vec<AutomationActor>, AgentsError> {
    rows.into_iter().map(AutomationActor::try_from).collect()
}
