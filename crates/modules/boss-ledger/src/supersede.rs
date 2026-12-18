//! Append-only correction path for `financial_facts`.
//!
//! A bad row is retracted with a "supersede" marker rather than a
//! `DELETE` — deleting it would break the append-only invariant the
//! audit_log + financial_facts contract enforces, losing the bad-row
//! evidence and making the projection un-rederivable from history.
//! The supersede tombstone is the only way to retract a fact without
//! breaking provenance.
//!
//! The bad row stays in the table; `supersede_reason` records *why*
//! it was retired; the optional `superseded_by` documents a
//! corrected replacement fact. Rebuild + replay-check paths skip rows
//! where `supersede_reason IS NOT NULL`. The supersede itself emits a
//! `ledger.fact.superseded` audit_log event, so a full rebuild from
//! `audit_log` reproduces the live state.
//!
//! Convention recap (mirrors the schema/40-ledger.sql comment block):
//!   - `supersede_reason IS NULL` → live row
//!   - `supersede_reason IS NOT NULL` → retired row (skipped by
//!     rebuild / replay-check)
//!   - `superseded_by IS NOT NULL` → optional pointer to the
//!     corrected replacement fact

use serde::{Deserialize, Serialize};
use sqlx::Postgres;
use uuid::Uuid;

use crate::error::LedgerError;

/// Look-up key + correction metadata. We key supersedes on the
/// natural `(kind, source_table, source_id)` triple — not the
/// fact's UUID — because live writers assign random UUIDs while
/// rebuilds derive deterministic UUIDv5 ids; only the natural key
/// is stable across both paths.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SupersedeRequest {
    pub kind: String,
    pub source_table: Option<String>,
    pub source_id: Option<String>,
    pub reason: String,
    /// Optional pointer to a corrected replacement fact. The
    /// replacement must be inserted separately via the originating
    /// domain's normal write path, with a *different* source_id so
    /// the unique index on `(kind, source_table, source_id)` keeps
    /// holding. We store its UUID here purely for documentation.
    #[serde(default)]
    pub superseded_by: Option<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupersedeOutcome {
    /// The fact was active; it's now superseded and any
    /// dependent gl_journal_entries were dropped.
    Applied { fact_id: Uuid, entries_dropped: u64 },
    /// The fact was already superseded — caller should treat as
    /// a no-op (HTTP 409). We surface the existing reason so the
    /// caller can show it to the operator.
    AlreadySuperseded { fact_id: Uuid, reason: String },
    /// No fact exists for the natural key (HTTP 404).
    NotFound,
    /// The fact's period is locked. Mutating its totals would
    /// silently re-open a closed period; reject so the operator
    /// must explicitly unlock first (HTTP 409).
    LockedPeriod { fact_id: Uuid, period_id: Uuid },
}

/// Apply a supersede inside an existing transaction. Caller is
/// responsible for committing + emitting the
/// `ledger.fact.superseded` audit-log event.
pub async fn apply_supersede_in_tx(
    tx: &mut sqlx::Transaction<'_, Postgres>,
    req: &SupersedeRequest,
) -> Result<SupersedeOutcome, LedgerError> {
    // 1. Resolve the natural key to a single fact row.
    let row: Option<(Uuid, chrono::NaiveDate, Option<String>)> = sqlx::query_as(
        "SELECT id, happened_on, supersede_reason \
         FROM financial_facts \
         WHERE kind = $1 \
           AND source_table IS NOT DISTINCT FROM $2 \
           AND source_id    IS NOT DISTINCT FROM $3 \
         LIMIT 1",
    )
    .bind(&req.kind)
    .bind(&req.source_table)
    .bind(&req.source_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| LedgerError::Storage(e.to_string()))?;

    let Some((fact_id, happened_on, existing_reason)) = row else {
        return Ok(SupersedeOutcome::NotFound);
    };

    if let Some(reason) = existing_reason {
        return Ok(SupersedeOutcome::AlreadySuperseded { fact_id, reason });
    }

    // 2. Refuse to mutate a locked period. Locked-period totals
    //    are immutable by audit policy — reopening a period is a
    //    separate, audited action. The fact may not have a
    //    `gl_periods` row yet (events outside the open-period
    //    window stay un-bucketed); in that case we treat it as
    //    not-locked.
    let period_status: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT id, status FROM gl_periods \
         WHERE kind = 'month' \
           AND $1 BETWEEN starts_on AND ends_on \
         LIMIT 1",
    )
    .bind(happened_on)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| LedgerError::Storage(e.to_string()))?;
    if let Some((period_id, status)) = period_status
        && status == "locked"
    {
        return Ok(SupersedeOutcome::LockedPeriod { fact_id, period_id });
    }

    // 3. Mark as superseded. supersede_reason being non-NULL is
    //    what the rebuild path uses to skip the row.
    sqlx::query(
        "UPDATE financial_facts \
         SET supersede_reason = $1, superseded_by = $2 \
         WHERE id = $3",
    )
    .bind(&req.reason)
    .bind(req.superseded_by)
    .bind(fact_id)
    .execute(&mut **tx)
    .await
    .map_err(|e| LedgerError::Storage(e.to_string()))?;

    // 4. Drop the dependent journal-entry rows so the projection
    //    immediately reflects the retraction. The next rebuild
    //    won't recreate them (the fact-row filter excludes
    //    superseded rows). gl_journal_lines cascades via the FK
    //    on entry_id.
    let entries_dropped = sqlx::query("DELETE FROM gl_journal_entries WHERE fact_id = $1")
        .bind(fact_id)
        .execute(&mut **tx)
        .await
        .map_err(|e| LedgerError::Storage(e.to_string()))?
        .rows_affected();

    Ok(SupersedeOutcome::Applied {
        fact_id,
        entries_dropped,
    })
}

/// Replay every `ledger.fact.superseded` event from `audit_log`
/// and re-apply it to `financial_facts`. Called by
/// `rebuild_facts_in_tx` after the projection pass so a clean
/// rebuild reproduces the live supersede state.
///
/// Re-applying is UPDATE-by-natural-key, so it's idempotent: if
/// a row was already marked superseded by a prior pass, the same
/// values get rewritten with no observable effect. Returns the
/// number of supersede events processed.
pub async fn replay_supersede_events_in_tx(
    tx: &mut sqlx::Transaction<'_, Postgres>,
) -> Result<u64, LedgerError> {
    // `ORDER BY id` = commit order, so last-write-wins replays in the
    // order operators actually superseded. Timestamp order is
    // incoherent across the sim-to-wall stamp transition (sim time
    // retired from the record, David 2026-08-22, packet a7a4cae5),
    // and its `event_id` tiebreak was a random UUID.
    let events: Vec<(serde_json::Value,)> = sqlx::query_as(
        "SELECT payload FROM audit_log \
         WHERE kind = 'ledger.fact.superseded' \
         ORDER BY id",
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(|e| LedgerError::Storage(e.to_string()))?;

    let mut applied: u64 = 0;
    for (payload,) in events {
        let kind = payload.get("kind").and_then(|v| v.as_str()).unwrap_or("");
        let source_table = payload
            .get("source_table")
            .and_then(|v| v.as_str())
            .map(String::from);
        let source_id = payload
            .get("source_id")
            .and_then(|v| v.as_str())
            .map(String::from);
        let reason = payload.get("reason").and_then(|v| v.as_str()).unwrap_or("");
        let superseded_by = payload
            .get("superseded_by")
            .and_then(|v| v.as_str())
            .and_then(|s| Uuid::parse_str(s).ok());

        if kind.is_empty() {
            continue;
        }

        sqlx::query(
            "UPDATE financial_facts \
             SET supersede_reason = $1, superseded_by = $2 \
             WHERE kind = $3 \
               AND source_table IS NOT DISTINCT FROM $4 \
               AND source_id    IS NOT DISTINCT FROM $5",
        )
        .bind(reason)
        .bind(superseded_by)
        .bind(kind)
        .bind(&source_table)
        .bind(&source_id)
        .execute(&mut **tx)
        .await
        .map_err(|e| LedgerError::Storage(e.to_string()))?;

        applied += 1;
    }

    Ok(applied)
}

// --- retiring a fact that has no row ---------------------------------------
//
// Backlog 4e87172f, design fcd30538 Q1 (David, 2026-11-30). A
// `receive-a-sponsorship` recognize step completed with no amount on it
// (job eac2405c, October 2026). The live projector rolls a fact back
// with the entry it cannot post (`live_facts::record_and_post`), the
// facts rebuild records the fact alone (`rebuild_facts_in_tx`), and so
// the nightly deep replay check read `only-in-replay` for it every night
// from 2026-12-02 to 2026-12-14 — a red for a known reason, which hides
// any new one. The supersede door above cannot retire it: there is no
// row, so it answers NotFound. And October cannot be reopened to book
// the money by hand, because an open month re-posts every fact the log
// projects into it and this one fails to post.
//
// This door inserts the row the rebuild would write, already retired, and
// stages the `ledger.fact.superseded` the rebuild replays — one
// transaction, no entry, so live equals rebuilt and no money moves. It
// does so only when the log's first event for the key projects the fact,
// no row holds it, and the newest published rule reads an amount the fact
// does not carry, with no integer amount anywhere in it, and no later
// event for the key carries one (a storage error is no verdict, and a
// refusal about the rules or the tenant's declarations is no proof of
// "never": reviews ba72b5a9, 2026-12-15, and f719f092, 2026-12-16). It never
// reads the period: the row it writes carries no entry, and a locked
// month's checksum covers entries alone, so the supersede door's
// locked-month refusal has nothing to protect here.

/// Longest reason the door records. The reason rides the event and the
/// row, and a record that grows with its input is bounded at the door.
pub const MAX_REASON_BYTES: usize = 2000;

/// The event that projects the fact, the fact's natural key, and why.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetireUnpostableRequest {
    pub event_id: Uuid,
    pub kind: String,
    pub source_table: String,
    pub source_id: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetireOutcome {
    /// The row was inserted retired and the event staged, in one commit.
    /// `cannot_post` is the active rules' own refusal.
    Retired { fact_id: Uuid, cannot_post: String },
    /// A retired row already holds the key: nothing changed.
    AlreadyRetired { fact_id: Uuid, reason: String },
    /// Nothing was written.
    Refused(RetireRefusal),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetireRefusal {
    EmptyReason,
    ReasonTooLong {
        bytes: usize,
    },
    /// `audit_log` holds no event with that id.
    NoSuchEvent,
    /// The event is there and no projection rule turns it into a fact
    /// with that natural key.
    NotProjected,
    /// A live row holds the key: that is the supersede door's.
    RowExists {
        fact_id: Uuid,
    },
    /// The active rules post the fact, so it is not unpostable.
    CanPost,
    /// An earlier event in the log projects the same key. A rebuild
    /// records that one, so it is the event to judge (review ba72b5a9 F2).
    NotFirstEvent {
        first: Uuid,
    },
    /// A later event in the log projects the same key and carries an
    /// amount. Its delivery would post the money, and a retired row
    /// would make it post nothing (review f719f092 F3).
    FundedLater {
        later: Uuid,
    },
    /// No posting rule is published for the kind. Publishing one posts
    /// the fact, so "no rule yet" is not "never" (review ba72b5a9 F1).
    NoPostingRule {
        cannot_post: String,
    },
    /// The rules refused for a reason the fact itself does not prove
    /// permanent: a category, an account, a sign, a code rule's field.
    /// Each is the tenant's to fix, and the fix posts it (F1).
    NotProvenUnpostable {
        cannot_post: String,
    },
    /// The newest rule reads an amount the fact lacks, and the fact
    /// carries integer amounts elsewhere, at `found`: the rule may name
    /// the wrong path, and a version that reads one would post it
    /// (ba72b5a9 F3, f719f092 F1).
    AmountElsewhere {
        path: String,
        found: Vec<String>,
    },
}

impl std::fmt::Display for RetireRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyReason => write!(f, "a retire needs a non-empty reason"),
            Self::ReasonTooLong { bytes } => write!(
                f,
                "the reason is {bytes} bytes; the door records at most {MAX_REASON_BYTES}"
            ),
            Self::NoSuchEvent => write!(f, "audit_log holds no event with that id"),
            Self::NotProjected => write!(
                f,
                "no projection rule turns that event into a fact with that kind, source_table and source_id"
            ),
            Self::RowExists { fact_id } => write!(
                f,
                "fact {fact_id} holds that key; retire it through POST /api/ledger/financial-facts/{fact_id}/supersede"
            ),
            Self::CanPost => write!(
                f,
                "the active posting rules post that fact, so it is not unpostable"
            ),
            Self::NotFirstEvent { first } => write!(
                f,
                "event {first} is earlier in the log and projects that key; a rebuild records it, so name it"
            ),
            Self::FundedLater { later } => write!(
                f,
                "event {later} is later in the log, projects that key and carries an amount; its delivery posts the money, so the key is not unpostable"
            ),
            Self::NoPostingRule { cannot_post } => write!(
                f,
                "no posting rule is published for that kind ({cannot_post}); publishing one posts the fact, so it is not unpostable"
            ),
            Self::NotProvenUnpostable { cannot_post } => write!(
                f,
                "the rules refuse that fact ({cannot_post}), but not for an amount the fact lacks; fix what they name and it posts"
            ),
            Self::AmountElsewhere { path, found } => write!(
                f,
                "the newest posting rule reads {path}, which the fact lacks, but the fact carries integer amounts at {}; the rule may name the wrong path",
                found.join(", ")
            ),
        }
    }
}

/// Most amount pointers a refusal names; the answer is bounded like the
/// reason is.
const MAX_AMOUNTS_NAMED: usize = 8;

/// The pointers of the integer amounts ANYWHERE in `payload`, each read
/// the way a posting rule reads an amount, in document order and at most
/// [`MAX_AMOUNTS_NAMED`]. A rule version can read any path, so an amount
/// is one a later version may post wherever it sits: review ba72b5a9 F3
/// caught one beside the path the rule reads, and review f719f092 F1 one
/// in another object (the deposit 877b7625 under a rule whose paths
/// moved), one at the top level read from below, one nested a level
/// down, and one a fee line beside it does not change. eac2405c's
/// payload holds none.
fn amounts_in(payload: &serde_json::Value) -> Vec<String> {
    amount_pointers(String::new(), payload)
        .take(MAX_AMOUNTS_NAMED)
        .collect()
}

/// Lazily, so [`amounts_in`] stops at its bound.
fn amount_pointers(at: String, value: &serde_json::Value) -> Box<dyn Iterator<Item = String> + '_> {
    use serde_json::Value;
    match value {
        Value::Object(map) => Box::new(map.iter().flat_map(move |(key, child)| {
            let key = key.replace('~', "~0").replace('/', "~1");
            amount_pointers(format!("{at}/{key}"), child)
        })),
        Value::Array(items) => Box::new(
            items
                .iter()
                .enumerate()
                .flat_map(move |(i, child)| amount_pointers(format!("{at}/{i}"), child)),
        ),
        leaf => Box::new(
            crate::rules::cents_from_payload(Some(leaf))
                .map(|_| at)
                .into_iter(),
        ),
    }
}

/// Judge, then retire, in one transaction: committed only on
/// [`RetireOutcome::Retired`], rolled back on every other answer.
pub async fn retire_unpostable(
    pool: &sqlx::PgPool,
    req: &RetireUnpostableRequest,
    stamp: &boss_core::publisher::EventStamp,
) -> Result<RetireOutcome, LedgerError> {
    use crate::rebuild_facts::{ProjectedFact, ProjectionRules, project_event};
    let refused = |r| Ok(RetireOutcome::Refused(r));
    if req.reason.trim().is_empty() {
        return refused(RetireRefusal::EmptyReason);
    }
    if req.reason.len() > MAX_REASON_BYTES {
        return refused(RetireRefusal::ReasonTooLong {
            bytes: req.reason.len(),
        });
    }
    let storage = |e: sqlx::Error| LedgerError::Storage(e.to_string());
    let mut tx = pool.begin().await.map_err(storage)?;

    let row: Option<(Uuid, Option<String>)> = sqlx::query_as(
        "SELECT id, supersede_reason FROM financial_facts \
         WHERE kind = $1 AND source_table = $2 AND source_id = $3",
    )
    .bind(&req.kind)
    .bind(&req.source_table)
    .bind(&req.source_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(storage)?;
    match row {
        Some((fact_id, Some(reason))) => {
            return Ok(RetireOutcome::AlreadyRetired { fact_id, reason });
        }
        Some((fact_id, None)) => return refused(RetireRefusal::RowExists { fact_id }),
        None => {}
    }

    // The log decides the fact: the same rules and the same projection
    // the rebuild runs over this row.
    type LogRow = (
        i64,
        Uuid,
        chrono::DateTime<chrono::Utc>,
        String,
        String,
        serde_json::Value,
    );
    let event: Option<LogRow> = sqlx::query_as(
        "SELECT id, event_id, timestamp, source, kind, payload FROM audit_log \
         WHERE event_id = $1 ORDER BY id LIMIT 1",
    )
    .bind(req.event_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(storage)?;
    let Some((log_id, _, timestamp, source, event_kind, payload)) = event else {
        return refused(RetireRefusal::NoSuchEvent);
    };
    let rules = ProjectionRules::load_in_tx(&mut tx).await?;
    let projects_key = |kind: &str,
                        at: chrono::DateTime<chrono::Utc>,
                        source: &str,
                        payload: &serde_json::Value| {
        rules
            .matching(kind, payload)
            .filter_map(|rule| project_event(rule, at, source, payload).ok())
            .find(|p| {
                p.fact_kind == req.kind
                    && p.source_table == req.source_table
                    && p.source_id == req.source_id
            })
    };
    let Some(projected) = projects_key(&event_kind, timestamp, &source, &payload) else {
        return refused(RetireRefusal::NotProjected);
    };
    // Every other event in the log that projects the key. The rows are
    // narrowed in SQL by each giving rule's source id, as post-from-log's
    // `earlier_giver` asks, then judged by the projection itself: the
    // scan this replaces read every earlier event of every projected kind,
    // payload and all, into the API's memory (review f719f092 F2).
    let mut others: Vec<(i64, Uuid, ProjectedFact)> = Vec::new();
    for rule in rules.giving(&req.kind) {
        let (at, keys) = rule.source_id_sql();
        let rows: Vec<LogRow> = sqlx::query_as(&format!(
            "SELECT id, event_id, timestamp, source, kind, payload FROM audit_log \
             WHERE kind = $1 AND {at} = $3 AND id <> $4 ORDER BY id"
        ))
        .bind(&rule.event_kind)
        .bind(keys.as_slice())
        .bind(&req.source_id)
        .bind(log_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(storage)?;
        others.extend(
            rows.into_iter()
                .filter_map(|(id, event, at, source, kind, payload)| {
                    projects_key(&kind, at, &source, &payload).map(|p| (id, event, p))
                }),
        );
    }
    others.sort_by_key(|(id, ..)| *id);
    // The rebuild records the FIRST event in id order that projects the
    // key (insert-if-absent), so that is the event to judge, and the row
    // written here must be the one it writes (review ba72b5a9 F2).
    if let Some((_, first, _)) = others.iter().find(|(id, ..)| *id < log_id) {
        return refused(RetireRefusal::NotFirstEvent { first: *first });
    }
    // A later event that carries an amount posts the money when it is
    // delivered, unless a retired row already holds the key (review
    // f719f092 F3). One with no amount posts nothing either way.
    if let Some((_, later, _)) = others
        .iter()
        .find(|(id, _, p)| *id > log_id && !amounts_in(&p.payload).is_empty())
    {
        return refused(RetireRefusal::FundedLater { later: *later });
    }

    // Can it ever post? The rule evaluation alone, before any period is
    // read, so a locked month is no answer either way.
    let fact_id =
        crate::events::deterministic_fact_id(&req.kind, &req.source_table, &req.source_id);
    if crate::rules::is_gl_inert(&req.kind) {
        return refused(RetireRefusal::CanPost);
    }
    let fact = crate::types::FactRef {
        id: fact_id,
        kind: &projected.fact_kind,
        happened_on: projected.happened_on,
        payload: &projected.payload,
    };
    let refusal = match crate::postgres::evaluate_active(&mut tx, &fact).await {
        Ok(_) => return refused(RetireRefusal::CanPost),
        Err(e @ LedgerError::Storage(_)) => return Err(e),
        Err(e) => e,
    };
    let cannot_post = refusal.to_string();
    // A refusal is "never" only when it is about the FACT, which the log
    // holds immutably, and not about the rules or the tenant's
    // declarations, which change (review ba72b5a9 F1: "no rule yet" was
    // read as "never", and a funded sponsorship was retired for good).
    // One shape proves it: the newest published rule reads an amount the
    // fact does not carry, and the fact carries no integer amount
    // anywhere, so no rule version, whatever path it reads, would post it
    // (ba72b5a9 F3; f719f092 F1 found the funded facts that "beside the
    // path" missed). That is eac2405c: a recognize step with a note and
    // no amount.
    // Everything else is refused, naming why.
    let Some(rule) =
        crate::posting_rules::load_newest_rule_in_tx(&mut tx, &projected.fact_kind).await?
    else {
        return refused(match refusal {
            LedgerError::UnknownFactKind(_) => RetireRefusal::NoPostingRule { cannot_post },
            _ => RetireRefusal::NotProvenUnpostable { cannot_post },
        });
    };
    let lacks = |path: &str| {
        projected
            .payload
            .pointer(path)
            .is_none_or(serde_json::Value::is_null)
    };
    let Some(missing) = rule
        .lines
        .iter()
        .map(|l| l.amount_path.as_str())
        .find(|p| lacks(p))
    else {
        // Every amount the rule reads is there: the refusal is the
        // rule's (a sign, a zero, a shape), not an absence.
        return refused(RetireRefusal::NotProvenUnpostable { cannot_post });
    };
    let found = amounts_in(&projected.payload);
    if !found.is_empty() {
        return refused(RetireRefusal::AmountElsewhere {
            path: missing.to_string(),
            found,
        });
    }

    let recorded = crate::events::record_fact_in_tx(&mut tx, projected.as_write()).await?;
    if !recorded.inserted {
        // A writer landed the row between the read above and this insert.
        return refused(RetireRefusal::RowExists {
            fact_id: recorded.id,
        });
    }
    sqlx::query("UPDATE financial_facts SET supersede_reason = $1 WHERE id = $2")
        .bind(&req.reason)
        .bind(recorded.id)
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
    // The keys `replay_supersede_events_in_tx` reads, plus the event the
    // door judged and the rules' refusal, so the record says why.
    crate::events::record_ledger_event_in_tx(
        &mut tx,
        stamp,
        "ledger.fact.superseded",
        serde_json::json!({
            "fact_id": recorded.id,
            "kind": req.kind,
            "source_table": req.source_table,
            "source_id": req.source_id,
            "reason": req.reason,
            "superseded_by": null,
            "event_id": req.event_id,
            "cannot_post": cannot_post,
        }),
    )
    .await?;
    tx.commit().await.map_err(storage)?;
    Ok(RetireOutcome::Retired {
        fact_id: recorded.id,
        cannot_post,
    })
}
