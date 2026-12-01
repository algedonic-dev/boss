use std::collections::BTreeMap;

use boss_core::publisher::EventStamp;
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, PgPool, types::Json};

use super::{
    AuthoredRule, MAX_BODY_BYTES, MAX_NAME_BYTES, Mutation, WriteError, bounded_text, check,
};

const RULE_PUBLISHED: &str = "rules.rule.published";

fn storage(error: impl std::fmt::Display) -> WriteError {
    WriteError::Storage(error.to_string())
}

// No generic JSON shape qualifies for direct publication. Keep these reserved
// names protected too, even if a caller supplies the one eligible kind.
fn require_unheld(key: &str) -> Result<(), WriteError> {
    if matches!(
        key,
        "seat-standby-roster" | "company-outcomes" | "native-auth-client"
    ) {
        return Err(WriteError::Held(
            "this operating rule requires David's exact-byte passkey approval; the signed publication path is unavailable".into(),
        ));
    }
    Ok(())
}

fn check_for_write(row: &AuthoredRule) -> Result<(), WriteError> {
    require_unheld(&row.kind)?;
    check(row).map_err(WriteError::Invalid)?;
    if serde_json::to_vec(row).map_err(storage)?.len() > MAX_BODY_BYTES {
        return Err(WriteError::Invalid(
            "the rule exceeds the authored row size limit".into(),
        ));
    }
    Ok(())
}

fn conflict(newest: i32, reason: String) -> WriteError {
    WriteError::Conflict { newest, reason }
}

async fn published_row(
    tx: &mut PgConnection,
    name: &str,
    version: Option<i32>,
) -> Result<Option<AuthoredRule>, WriteError> {
    let row: Option<Json<AuthoredRule>> = sqlx::query_scalar(
        "SELECT to_jsonb(r) FROM (
            SELECT name, version, reader, kind, owner_station, value, why
            FROM operating_rules WHERE name = $1 AND (
                ($2::int IS NULL AND status = 'active') OR
                (version = $2 AND status IN ('active', 'retired'))
            )
         ) AS r",
    )
    .bind(name)
    .bind(version)
    .fetch_optional(tx)
    .await
    .map_err(storage)?;
    Ok(row.map(|Json(rule)| rule))
}

fn diff(prior: Option<&AuthoredRule>, next: &AuthoredRule) -> Value {
    let fields = |row: &AuthoredRule| {
        BTreeMap::from([
            ("reader", json!(row.reader)),
            ("kind", json!(row.kind)),
            ("owner_station", json!(row.owner_station)),
            ("value", row.value.clone()),
            ("why", json!(row.why)),
        ])
    };
    let prior = prior.map(fields).unwrap_or_default();
    let mut changed = Map::new();
    for (key, after) in fields(next) {
        let before = prior.get(key);
        if before != Some(&after) {
            changed.insert(key.to_owned(), json!({"before": before, "after": after}));
        }
    }
    Value::Object(changed)
}

pub(crate) async fn write(
    pool: &PgPool,
    name: &str,
    mutation: Mutation,
    stamp: &EventStamp,
) -> Result<Value, WriteError> {
    if !bounded_text(name, MAX_NAME_BYTES) {
        return Err(WriteError::Invalid(
            "the path must name a bounded operating rule".into(),
        ));
    }
    require_unheld(name)?;
    let mutation = match mutation {
        Mutation::Publish(row) => {
            let row: AuthoredRule = serde_json::from_value(row)
                .map_err(|error| WriteError::Invalid(error.to_string()))?;
            if row.name != name {
                return Err(WriteError::Invalid(format!(
                    "the body declares {} but the path names {name}",
                    row.name
                )));
            }
            check_for_write(&row)?;
            Prepared::Publish(row)
        }
        Mutation::Revert { to, over, why } => {
            if to < 1 || over < 1 {
                return Err(WriteError::Invalid(
                    "to and over must be positive versions".into(),
                ));
            }
            Prepared::Revert { to, over, why }
        }
    };

    let mut tx = pool.begin().await.map_err(storage)?;
    // One lineage lock, including a name with no row yet. Read the floor
    // again after acquiring it so a waiting writer sees the winner.
    let newest =
        crate::declared_version::lock_and_read_newest(&mut tx, "operating_rules", "name", name)
            .await
            .map_err(storage)?;
    let next = newest
        .checked_add(1)
        .ok_or_else(|| conflict(newest, format!("{name} has exhausted its version range")))?;
    let prior = published_row(&mut tx, name, None).await?;
    let (row, reverted_from) = match mutation {
        Prepared::Publish(row) => {
            if row.version != next {
                return Err(conflict(newest, format!("{name} must declare v{next}")));
            }
            (row, None)
        }
        Prepared::Revert { to, over, why } => {
            if over != newest {
                return Err(conflict(
                    newest,
                    format!("{name} is no longer at expected v{over}"),
                ));
            }
            let mut row = published_row(&mut tx, name, Some(to))
                .await?
                .ok_or_else(|| WriteError::NotFound {
                    name: name.into(),
                    version: to,
                })?;
            row.version = next;
            row.why = why;
            check_for_write(&row)?;
            (row, Some(to))
        }
    };
    if let Some(prior) = &prior {
        require_unheld(&prior.kind)?;
        if (
            prior.reader.as_str(),
            prior.kind.as_str(),
            prior.owner_station.as_str(),
        ) != (
            row.reader.as_str(),
            row.kind.as_str(),
            row.owner_station.as_str(),
        ) {
            return Err(conflict(
                newest,
                format!("{name} already has a different rule identity"),
            ));
        }
        if serde_json::to_vec(prior).map_err(storage)?.len() > MAX_BODY_BYTES {
            return Err(WriteError::Storage(
                "active rule exceeds the bounded audit size".into(),
            ));
        }
    }

    sqlx::query(
        "UPDATE operating_rules SET status = 'retired' WHERE name = $1 AND status = 'active'",
    )
    .bind(name)
    .execute(&mut *tx)
    .await
    .map_err(storage)?;
    sqlx::query(
        "INSERT INTO operating_rules (name, version, status, reader, kind, owner_station, value, why) \
         VALUES ($1, $2, 'active', $3, $4, $5, $6, $7)",
    )
    .bind(name)
    .bind(row.version)
    .bind(&row.reader)
    .bind(&row.kind)
    .bind(&row.owner_station)
    .bind(&row.value)
    .bind(&row.why)
    .execute(&mut *tx)
    .await
    .map_err(storage)?;

    let event = stamp.event(
        RULE_PUBLISHED,
        json!({
            "name": name, "prior_version": prior.as_ref().map(|row| row.version),
            "new_version": row.version, "reverted_from": reverted_from, "why": row.why,
            "diff": diff(prior.as_ref(), &row),
        }),
    );
    boss_events::outbox::record_event_in_tx(&mut tx, &event)
        .await
        .map_err(storage)?;
    let mut written = serde_json::to_value(row).map_err(storage)?;
    written["status"] = json!("active");
    tx.commit().await.map_err(storage)?;
    Ok(written)
}

enum Prepared {
    Publish(AuthoredRule),
    Revert { to: i32, over: i32, why: String },
}
