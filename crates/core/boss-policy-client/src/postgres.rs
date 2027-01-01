//! Postgres adapter for `PolicyRepository`.
//!
//! Backs the three tables from `infra/postgres/schema/04-policy.sql`:
//!   - `policy_rules` — role × resource × action → scope
//!   - `policy_user_overrides` — per-user exceptions (delegation)
//!   - `policy_rule_audit` — append-only change log
//!
//! All writes emit an audit row in the same transaction as the
//! primary mutation.

use async_trait::async_trait;
use sqlx::PgPool;

use crate::port::{
    Judge, JudgedWrite, PolicyError, PolicyRepository, ReconcileStats, RestsOn, Written, id_taken,
};
use crate::types::{Action, PolicyRule, Resource, Scope, UserOverride};

/// Refresh the caller's actual transaction budget before each policy query.
/// This adapter-local port supplies no policy or identity authority.
#[async_trait]
pub trait StatementRefresh: Send + Sync {
    async fn before_statement(&self, conn: &mut sqlx::PgConnection) -> Result<(), PolicyError>;
}

struct UnbudgetedStatements;
#[async_trait]
impl StatementRefresh for UnbudgetedStatements {
    async fn before_statement(&self, _conn: &mut sqlx::PgConnection) -> Result<(), PolicyError> {
        Ok(())
    }
}

pub struct PgPolicy {
    pool: PgPool,
}

impl PgPolicy {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn begin(&self) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, PolicyError> {
        self.pool
            .begin()
            .await
            .map_err(|e| PolicyError::Storage(e.to_string()))
    }

    /// Read through the selector's actual transaction, using this adapter's
    /// parsers and the existing override precedence. The caller holds the
    /// policy writer locks; a pool reread would not consume those owners.
    pub async fn selection_rows_in(
        conn: &mut sqlx::PgConnection,
        user_id: &str,
    ) -> Result<(Vec<PolicyRule>, Vec<UserOverride>), PolicyError> {
        Self::selection_rows_budgeted_in(conn, user_id, &UnbudgetedStatements).await
    }

    pub async fn selection_rows_budgeted_in(
        conn: &mut sqlx::PgConnection,
        user_id: &str,
        refresh: &dyn StatementRefresh,
    ) -> Result<(Vec<PolicyRule>, Vec<UserOverride>), PolicyError> {
        refresh.before_statement(conn).await?;
        let rules: Vec<RuleRow> = sqlx::query_as(
            "SELECT id, role, resource, action, scope, active FROM policy_rules ORDER BY role, resource, action",
        ).fetch_all(&mut *conn).await.map_err(|e| PolicyError::Storage(e.to_string()))?;
        // Retain expired rows in their original order: the shared evaluator
        // decides expiry once at the commit door, rather than hiding inputs.
        refresh.before_statement(conn).await?;
        let overrides: Vec<OverrideRow> = sqlx::query_as(
            "SELECT id, user_id, resource, action, scope, reason, expires_at FROM policy_user_overrides WHERE user_id = $1 ORDER BY created_at DESC",
        ).bind(user_id).fetch_all(&mut *conn).await.map_err(|e| PolicyError::Storage(e.to_string()))?;
        Ok((
            rules
                .into_iter()
                .map(RuleRow::into_rule)
                .collect::<Result<_, _>>()?,
            overrides
                .into_iter()
                .map(OverrideRow::into_override)
                .collect::<Result<_, _>>()?,
        ))
    }
}

fn parse_action(s: &str) -> Result<Action, PolicyError> {
    s.parse()
        .map_err(|e| PolicyError::Storage(format!("action: {e}")))
}

fn parse_resource(s: &str) -> Result<Resource, PolicyError> {
    s.parse()
        .map_err(|e| PolicyError::Storage(format!("resource: {e}")))
}

fn parse_scope(s: &str) -> Result<Scope, PolicyError> {
    Scope::from_db_string(s).map_err(|e| PolicyError::Storage(format!("scope: {e}")))
}

#[derive(sqlx::FromRow)]
struct RuleRow {
    id: String,
    role: String,
    resource: String,
    action: String,
    scope: String,
    active: bool,
}

impl RuleRow {
    fn into_rule(self) -> Result<PolicyRule, PolicyError> {
        Ok(PolicyRule {
            id: self.id,
            role: self.role,
            resource: parse_resource(&self.resource)?,
            action: parse_action(&self.action)?,
            scope: parse_scope(&self.scope)?,
            active: self.active,
        })
    }
}

#[derive(sqlx::FromRow)]
struct OverrideRow {
    id: String,
    user_id: String,
    resource: String,
    action: String,
    scope: String,
    reason: String,
    expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl OverrideRow {
    fn into_override(self) -> Result<UserOverride, PolicyError> {
        Ok(UserOverride {
            id: self.id,
            user_id: self.user_id,
            resource: parse_resource(&self.resource)?,
            action: parse_action(&self.action)?,
            scope: parse_scope(&self.scope)?,
            reason: self.reason,
            expires_at: self.expires_at,
        })
    }
}

async fn commit(tx: sqlx::Transaction<'static, sqlx::Postgres>) -> Result<(), PolicyError> {
    tx.commit()
        .await
        .map_err(|e| PolicyError::Storage(e.to_string()))
}

/// The unique index that lets one packet leave one audit row
/// (infra/postgres/schema/20261228150000-one-policy-write-per-packet.sql).
const ONE_WRITE_PER_PACKET: &str = "policy_rule_audit_packet";

/// The audit row of the write `conn` holds open, naming the packet it was
/// made for when there is one.
async fn audited(
    conn: &mut sqlx::PgConnection,
    packet: Option<&str>,
    kind: &str,
    target: &str,
    changed_by: &str,
    before: Option<serde_json::Value>,
    after: Option<serde_json::Value>,
) -> Result<Written, PolicyError> {
    let audit_row: i64 = sqlx::query_scalar(
        "INSERT INTO policy_rule_audit (kind, target_id, changed_by, before, after, packet_id) \
         VALUES ($1, $2, $3, $4, $5, $6) RETURNING id",
    )
    .bind(kind)
    .bind(target)
    .bind(changed_by)
    .bind(&before)
    .bind(&after)
    .bind(packet)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| {
        let broke = e.as_database_error().and_then(|d| d.constraint());
        if broke != Some(ONE_WRITE_PER_PACKET) {
            return PolicyError::Storage(e.to_string());
        }
        PolicyError::Conflict(format!(
            "packet {} was written by another request while this one was judged; ask again and \
             its answer is the row that one left",
            packet.unwrap_or_default()
        ))
    })?;
    Ok(Written {
        audit_row,
        changed_by: changed_by.to_string(),
        before: before.unwrap_or_default(),
        after: after.unwrap_or_default(),
    })
}

type WrittenRow = (
    i64,
    String,
    Option<serde_json::Value>,
    Option<serde_json::Value>,
);

async fn written_in(
    conn: &mut sqlx::PgConnection,
    packet: &str,
) -> Result<Option<Written>, PolicyError> {
    let row: Option<WrittenRow> = sqlx::query_as(
        "SELECT id, changed_by, before, after FROM policy_rule_audit WHERE packet_id = $1",
    )
    .bind(packet)
    .fetch_optional(conn)
    .await
    .map_err(|e| PolicyError::Storage(e.to_string()))?;
    Ok(row.map(|(audit_row, changed_by, before, after)| Written {
        audit_row,
        changed_by,
        before: before.unwrap_or_default(),
        after: after.unwrap_or_default(),
    }))
}

/// The four writes, each on a transaction its caller owns.
impl PgPolicy {
    async fn upsert_rule_in(
        conn: &mut sqlx::PgConnection,
        rule: &PolicyRule,
        changed_by: &str,
        packet: Option<&str>,
        judge: Judge<'_, PolicyRule>,
    ) -> Result<Written, PolicyError> {
        // The row this write would change, active or not, locked until
        // the write commits — and judged here, not by an earlier port
        // call that another writer could race (backlog b8e75382, F5).
        let existing: Option<RuleRow> = sqlx::query_as(
            "SELECT id, role, resource, action, scope, active \
             FROM policy_rules WHERE id = $1 FOR UPDATE",
        )
        .bind(&rule.id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| PolicyError::Storage(e.to_string()))?;
        let existing = existing.map(RuleRow::into_rule).transpose()?;
        judge(existing.as_ref()).map_err(PolicyError::Refused)?;

        // Capture the pre-image for the audit log.
        let before: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT row_to_json(r) FROM policy_rules r WHERE id = $1")
                .bind(&rule.id)
                .fetch_optional(&mut *conn)
                .await
                .map_err(|e| PolicyError::Storage(e.to_string()))?;

        // A missing row cannot be locked, so a write judged against "no
        // row" inserts or fails: if another writer created the row after
        // the read above, updating it would apply a Create's judgement to
        // an Update.
        let conflict = if existing.is_some() {
            "ON CONFLICT (id) DO UPDATE SET \
                scope = EXCLUDED.scope, \
                active = EXCLUDED.active, \
                updated_at = NOW(), \
                updated_by = EXCLUDED.updated_by"
        } else {
            "ON CONFLICT (id) DO NOTHING"
        };
        let written = sqlx::query(&format!(
            "INSERT INTO policy_rules (id, role, resource, action, scope, active, \
                created_at, created_by, updated_at, updated_by) \
             VALUES ($1, $2, $3, $4, $5, $6, NOW(), $7, NOW(), $7) {conflict}"
        ))
        .bind(&rule.id)
        .bind(&rule.role)
        .bind(rule.resource.as_str())
        .bind(rule.action.as_str())
        .bind(rule.scope.to_db_string())
        .bind(rule.active)
        .bind(changed_by)
        .execute(&mut *conn)
        .await
        .map_err(|e| PolicyError::Storage(e.to_string()))?;
        if written.rows_affected() == 0 {
            return Err(PolicyError::Conflict(format!(
                "rule {} was created by another write while this one was judged as its \
                 creation; read it and send the write again",
                rule.id
            )));
        }

        let after = serde_json::to_value(rule).ok();

        audited(
            conn,
            packet,
            "rule.upsert",
            &rule.id,
            changed_by,
            before,
            after,
        )
        .await
    }

    async fn deactivate_rule_in(
        conn: &mut sqlx::PgConnection,
        id: &str,
        changed_by: &str,
        packet: Option<&str>,
        judge: Judge<'_, PolicyRule>,
    ) -> Result<Written, PolicyError> {
        // The row this retirement changes, locked until it commits and
        // judged here (car 3 of design 1c4e42e1: the retirement was the
        // one policy write no judge saw).
        let existing: Option<RuleRow> = sqlx::query_as(
            "SELECT id, role, resource, action, scope, active \
             FROM policy_rules WHERE id = $1 FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| PolicyError::Storage(e.to_string()))?;
        let Some(existing) = existing.map(RuleRow::into_rule).transpose()? else {
            return Err(PolicyError::NotFound(id.to_string()));
        };
        judge(Some(&existing)).map_err(PolicyError::Refused)?;

        let before: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT row_to_json(r) FROM policy_rules r WHERE id = $1")
                .bind(id)
                .fetch_optional(&mut *conn)
                .await
                .map_err(|e| PolicyError::Storage(e.to_string()))?;

        if before.is_none() {
            return Err(PolicyError::NotFound(id.to_string()));
        }

        sqlx::query(
            "UPDATE policy_rules SET active = FALSE, updated_at = NOW(), updated_by = $2 \
             WHERE id = $1",
        )
        .bind(id)
        .bind(changed_by)
        .execute(&mut *conn)
        .await
        .map_err(|e| PolicyError::Storage(e.to_string()))?;

        audited(
            conn,
            packet,
            "rule.deactivate",
            id,
            changed_by,
            before,
            None,
        )
        .await
    }

    async fn upsert_user_override_in(
        conn: &mut sqlx::PgConnection,
        ov: &UserOverride,
        changed_by: &str,
        packet: Option<&str>,
        judge: Judge<'_, UserOverride>,
    ) -> Result<Written, PolicyError> {
        // The row on the conflict key, expired or not: the upsert below
        // rewrites THAT row, so it is the one judged (backlog b8e75382,
        // F5 — the door read live rows only, judged a revival a Create).
        let existing: Option<OverrideRow> = sqlx::query_as(
            "SELECT id, user_id, resource, action, scope, reason, expires_at \
             FROM policy_user_overrides \
             WHERE user_id = $1 AND resource = $2 AND action = $3 FOR UPDATE",
        )
        .bind(&ov.user_id)
        .bind(ov.resource.as_str())
        .bind(ov.action.as_str())
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| PolicyError::Storage(e.to_string()))?;
        let existing = existing.map(OverrideRow::into_override).transpose()?;
        judge(existing.as_ref()).map_err(PolicyError::Refused)?;

        // A new row under an id another key owns would violate the
        // primary key, which surfaced as a storage failure (S2 of the
        // hold review of car a8becd52). Named instead, as the Conflict
        // it is.
        if existing.is_none() {
            let owner: Option<OverrideRow> = sqlx::query_as(
                "SELECT id, user_id, resource, action, scope, reason, expires_at \
                 FROM policy_user_overrides WHERE id = $1",
            )
            .bind(&ov.id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| PolicyError::Storage(e.to_string()))?;
            if let Some(owner) = owner.map(OverrideRow::into_override).transpose()? {
                return Err(id_taken(ov, &owner));
            }
        }

        // The pre-image is the row the conflict key rewrites, which is
        // not always the one under the body's id.
        let before: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT row_to_json(o) FROM policy_user_overrides o \
             WHERE user_id = $1 AND resource = $2 AND action = $3",
        )
        .bind(&ov.user_id)
        .bind(ov.resource.as_str())
        .bind(ov.action.as_str())
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| PolicyError::Storage(e.to_string()))?;

        // As for rules: a write judged against no row inserts or fails.
        let conflict = if existing.is_some() {
            "ON CONFLICT (user_id, resource, action) DO UPDATE SET \
                scope = EXCLUDED.scope, \
                reason = EXCLUDED.reason, \
                expires_at = EXCLUDED.expires_at"
        } else {
            "ON CONFLICT (user_id, resource, action) DO NOTHING"
        };
        let written = sqlx::query(&format!(
            "INSERT INTO policy_user_overrides \
                (id, user_id, resource, action, scope, reason, expires_at, created_at, created_by) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, NOW(), $8) {conflict}"
        ))
        .bind(&ov.id)
        .bind(&ov.user_id)
        .bind(ov.resource.as_str())
        .bind(ov.action.as_str())
        .bind(ov.scope.to_db_string())
        .bind(&ov.reason)
        .bind(ov.expires_at)
        .bind(changed_by)
        .execute(&mut *conn)
        .await
        .map_err(|e| PolicyError::Storage(e.to_string()))?;
        if written.rows_affected() == 0 {
            return Err(PolicyError::Conflict(format!(
                "an override of {} on {} for {} was created by another write while this one was \
                 judged as its creation; read it and send the write again",
                ov.action.as_str(),
                ov.resource.as_str(),
                ov.user_id
            )));
        }

        let after = serde_json::to_value(ov).ok();

        audited(
            conn,
            packet,
            "override.upsert",
            &ov.id,
            changed_by,
            before,
            after,
        )
        .await
    }

    async fn deactivate_user_override_in(
        conn: &mut sqlx::PgConnection,
        id: &str,
        changed_by: &str,
        packet: Option<&str>,
        judge: Judge<'_, UserOverride>,
    ) -> Result<Written, PolicyError> {
        // Whether retiring this row widens anyone's access depends on
        // its scope and expiry now, so it is locked and judged here.
        let existing: Option<OverrideRow> = sqlx::query_as(
            "SELECT id, user_id, resource, action, scope, reason, expires_at \
             FROM policy_user_overrides WHERE id = $1 FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| PolicyError::Storage(e.to_string()))?;
        let Some(existing) = existing.map(OverrideRow::into_override).transpose()? else {
            return Err(PolicyError::NotFound(id.to_string()));
        };
        judge(Some(&existing)).map_err(PolicyError::Refused)?;

        let before: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT row_to_json(o) FROM policy_user_overrides o WHERE id = $1")
                .bind(id)
                .fetch_optional(&mut *conn)
                .await
                .map_err(|e| PolicyError::Storage(e.to_string()))?;

        if before.is_none() {
            return Err(PolicyError::NotFound(id.to_string()));
        }

        sqlx::query("UPDATE policy_user_overrides SET expires_at = NOW() WHERE id = $1")
            .bind(id)
            .execute(&mut *conn)
            .await
            .map_err(|e| PolicyError::Storage(e.to_string()))?;

        audited(
            conn,
            packet,
            "override.deactivate",
            id,
            changed_by,
            before,
            None,
        )
        .await
    }
}

/// Whether the row a signed change rests on is still the one that was
/// signed. The clock is read here, not at the transaction's start: the
/// lock before this may have waited past an override's end.
async fn holds_in(conn: &mut sqlx::PgConnection, fact: &RestsOn) -> Result<bool, PolicyError> {
    let storage = |e: sqlx::Error| PolicyError::Storage(e.to_string());
    match fact {
        RestsOn::Rule { id, row } => {
            let live: Option<RuleRow> = sqlx::query_as(
                "SELECT id, role, resource, action, scope, active FROM policy_rules WHERE id = $1",
            )
            .bind(id)
            .fetch_optional(conn)
            .await
            .map_err(storage)?;
            Ok(&live.map(RuleRow::into_rule).transpose()? == row)
        }
        RestsOn::EveryKind {
            user_id,
            action,
            row,
        } => {
            // One row at most: the three columns are the table's own key.
            let live: Option<OverrideRow> = sqlx::query_as(
                "SELECT id, user_id, resource, action, scope, reason, expires_at \
                 FROM policy_user_overrides \
                 WHERE user_id = $1 AND resource = $2 AND action = $3 \
                 AND (expires_at IS NULL OR expires_at > clock_timestamp())",
            )
            .bind(user_id)
            .bind(Resource::job().as_str())
            .bind(action.as_str())
            .fetch_optional(conn)
            .await
            .map_err(storage)?;
            Ok(&live.map(OverrideRow::into_override).transpose()? == row)
        }
    }
}

#[async_trait]
impl PolicyRepository for PgPolicy {
    async fn list_rules(&self) -> Result<Vec<PolicyRule>, PolicyError> {
        let rows: Vec<RuleRow> = sqlx::query_as(
            "SELECT id, role, resource, action, scope, active \
             FROM policy_rules WHERE active = TRUE ORDER BY role, resource, action",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| PolicyError::Storage(e.to_string()))?;

        rows.into_iter().map(|r| r.into_rule()).collect()
    }

    async fn rule_for(&self, id: &str) -> Result<Option<PolicyRule>, PolicyError> {
        let row: Option<RuleRow> = sqlx::query_as(
            "SELECT id, role, resource, action, scope, active \
             FROM policy_rules WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| PolicyError::Storage(e.to_string()))?;

        row.map(|r| r.into_rule()).transpose()
    }

    async fn upsert_rule_judged(
        &self,
        rule: &PolicyRule,
        changed_by: &str,
        judge: Judge<'_, PolicyRule>,
    ) -> Result<(), PolicyError> {
        let mut tx = self.begin().await?;
        Self::upsert_rule_in(&mut tx, rule, changed_by, None, judge).await?;
        commit(tx).await
    }

    async fn deactivate_rule_judged(
        &self,
        id: &str,
        changed_by: &str,
        judge: Judge<'_, PolicyRule>,
    ) -> Result<(), PolicyError> {
        let mut tx = self.begin().await?;
        Self::deactivate_rule_in(&mut tx, id, changed_by, None, judge).await?;
        commit(tx).await
    }

    async fn list_user_overrides(&self, user_id: &str) -> Result<Vec<UserOverride>, PolicyError> {
        let rows: Vec<OverrideRow> = sqlx::query_as(
            "SELECT id, user_id, resource, action, scope, reason, expires_at \
             FROM policy_user_overrides \
             WHERE user_id = $1 \
             AND (expires_at IS NULL OR expires_at > NOW()) \
             ORDER BY created_at DESC",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| PolicyError::Storage(e.to_string()))?;

        rows.into_iter().map(|r| r.into_override()).collect()
    }

    async fn user_override(&self, id: &str) -> Result<Option<UserOverride>, PolicyError> {
        let row: Option<OverrideRow> = sqlx::query_as(
            "SELECT id, user_id, resource, action, scope, reason, expires_at \
             FROM policy_user_overrides WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| PolicyError::Storage(e.to_string()))?;
        row.map(OverrideRow::into_override).transpose()
    }

    async fn upsert_user_override_judged(
        &self,
        ov: &UserOverride,
        changed_by: &str,
        judge: Judge<'_, UserOverride>,
    ) -> Result<(), PolicyError> {
        let mut tx = self.begin().await?;
        Self::upsert_user_override_in(&mut tx, ov, changed_by, None, judge).await?;
        commit(tx).await
    }

    async fn deactivate_user_override_judged(
        &self,
        id: &str,
        changed_by: &str,
        judge: Judge<'_, UserOverride>,
    ) -> Result<(), PolicyError> {
        let mut tx = self.begin().await?;
        Self::deactivate_user_override_in(&mut tx, id, changed_by, None, judge).await?;
        commit(tx).await
    }

    async fn write_for_packet(
        &self,
        packet: &str,
        changed_by: &str,
        rests_on: &[RestsOn],
        write: JudgedWrite<'_>,
    ) -> Result<Written, PolicyError> {
        let mut tx = self.begin().await?;
        // Every other policy writer waits until this commits, and this
        // waits for one already at a row: EXCLUSIVE also keeps out the
        // `FOR UPDATE` each writer starts with, so neither can hold what
        // the other waits for. Plain reads go on. The order is the job
        // selector's (`native_selection_store.rs`).
        sqlx::query("LOCK TABLE policy_rules, policy_user_overrides IN EXCLUSIVE MODE")
            .execute(&mut *tx)
            .await
            .map_err(|e| PolicyError::Storage(e.to_string()))?;
        if let Some(done) = written_in(&mut tx, packet).await? {
            return Ok(done);
        }
        for fact in rests_on {
            if !holds_in(&mut tx, fact).await? {
                return Err(fact.moved());
            }
        }
        let (by, packet) = (changed_by, Some(packet));
        let written = match write {
            JudgedWrite::Rule(rule, judge) => {
                Self::upsert_rule_in(&mut tx, rule, by, packet, judge).await?
            }
            JudgedWrite::RetireRule(id, judge) => {
                Self::deactivate_rule_in(&mut tx, id, by, packet, judge).await?
            }
            JudgedWrite::Override(ov, judge) => {
                Self::upsert_user_override_in(&mut tx, ov, by, packet, judge).await?
            }
            JudgedWrite::RetireOverride(id, judge) => {
                Self::deactivate_user_override_in(&mut tx, id, by, packet, judge).await?
            }
        };
        commit(tx).await?;
        Ok(written)
    }

    async fn written_for_packet(&self, packet: &str) -> Result<Option<Written>, PolicyError> {
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| PolicyError::Storage(e.to_string()))?;
        written_in(&mut conn, packet).await
    }

    async fn bootstrap_reconcile(
        &self,
        defaults: &[PolicyRule],
    ) -> Result<ReconcileStats, PolicyError> {
        let mut stats = ReconcileStats::default();
        for rule in defaults {
            // Read current row + its `updated_by` so we can decide
            // between insert / refresh / preserve in one place.
            let row: Option<(String, bool, String)> =
                sqlx::query_as("SELECT scope, active, updated_by FROM policy_rules WHERE id = $1")
                    .bind(&rule.id)
                    .fetch_optional(&self.pool)
                    .await
                    .map_err(|e| PolicyError::Storage(e.to_string()))?;

            match row {
                None => {
                    self.upsert_rule(rule, "bootstrap").await?;
                    stats.inserted += 1;
                }
                Some((scope, active, updated_by)) if updated_by == "bootstrap" => {
                    let scope_changed = scope != rule.scope.to_db_string();
                    let active_changed = active != rule.active;
                    if scope_changed || active_changed {
                        self.upsert_rule(rule, "bootstrap").await?;
                        stats.refreshed += 1;
                    } else {
                        stats.unchanged += 1;
                    }
                }
                Some(_) => {
                    stats.preserved += 1;
                }
            }
        }
        Ok(stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct RecordingRefresh {
        calls: AtomicUsize,
        refuse_at: Option<usize>,
        backend: i32,
    }

    #[async_trait]
    impl StatementRefresh for RecordingRefresh {
        async fn before_statement(&self, conn: &mut sqlx::PgConnection) -> Result<(), PolicyError> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if self.refuse_at == Some(call) {
                return Err(PolicyError::Refused(format!("refresh {call}")));
            }
            let backend: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(conn)
                .await
                .map_err(|error| PolicyError::Storage(error.to_string()))?;
            assert_eq!(
                backend, self.backend,
                "refresh must see the owning transaction"
            );
            Ok(())
        }
    }

    #[tokio::test]
    async fn first_refresh_refusal_precedes_any_policy_sql() {
        let db = boss_testing::TestDb::new().await;
        sqlx::query("DROP TABLE policy_rules CASCADE")
            .execute(&db.pool)
            .await
            .unwrap();
        let mut tx = db.pool.begin().await.unwrap();
        let refresh = RecordingRefresh {
            calls: AtomicUsize::new(0),
            refuse_at: Some(1),
            backend: 0,
        };
        let error = PgPolicy::selection_rows_budgeted_in(&mut tx, "fixture-user", &refresh)
            .await
            .unwrap_err();
        assert!(matches!(error, PolicyError::Refused(reason) if reason == "refresh 1"));
        assert_eq!(refresh.calls.load(Ordering::SeqCst), 1);
        tx.rollback().await.unwrap();
    }

    #[tokio::test]
    async fn second_refresh_refusal_precedes_the_override_query() {
        let db = boss_testing::TestDb::new().await;
        sqlx::query("DROP TABLE policy_user_overrides CASCADE")
            .execute(&db.pool)
            .await
            .unwrap();
        let mut tx = db.pool.begin().await.unwrap();
        let backend: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let refresh = RecordingRefresh {
            calls: AtomicUsize::new(0),
            refuse_at: Some(2),
            backend,
        };
        let error = PgPolicy::selection_rows_budgeted_in(&mut tx, "fixture-user", &refresh)
            .await
            .unwrap_err();
        assert!(matches!(error, PolicyError::Refused(reason) if reason == "refresh 2"));
        assert_eq!(refresh.calls.load(Ordering::SeqCst), 2);
        tx.rollback().await.unwrap();
    }

    #[tokio::test]
    async fn refresh_and_reader_consume_the_same_uncommitted_connection() {
        let db = boss_testing::TestDb::new().await;
        let mut tx = db.pool.begin().await.unwrap();
        sqlx::query("INSERT INTO policy_rules (id, role, resource, action, scope, active) VALUES ('fixture-owner:job:read', 'fixture-owner', 'job', 'read', 'all', TRUE)")
            .execute(&mut *tx).await.unwrap();
        let backend: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let refresh = RecordingRefresh {
            calls: AtomicUsize::new(0),
            refuse_at: None,
            backend,
        };
        let (rules, _) = PgPolicy::selection_rows_budgeted_in(&mut tx, "fixture-user", &refresh)
            .await
            .unwrap();
        assert!(rules.iter().any(|rule| rule.id == "fixture-owner:job:read"));
        assert_eq!(refresh.calls.load(Ordering::SeqCst), 2);
        let outside: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM policy_rules WHERE id = 'fixture-owner:job:read')",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert!(
            !outside,
            "a second pool read cannot see the uncommitted owning row"
        );
        tx.rollback().await.unwrap();
        assert!(
            PgPolicy::new(db.pool.clone())
                .rule_for("fixture-owner:job:read")
                .await
                .unwrap()
                .is_none()
        );
    }
}
