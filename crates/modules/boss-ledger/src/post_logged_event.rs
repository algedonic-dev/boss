//! Post a logged event whose fact the ledger refused, once the condition
//! that refused it has changed (backlog 63e667c6).
//!
//! The live projector keeps a fact and its entry in one transaction, so
//! a refused post leaves neither, and it acknowledges a refusal that
//! would repeat ([`crate::live_facts`]). Nothing runs the event again: on
//! 2026-12-16 the owner recorded money put in on 2026-09-24, September
//! was locked, and reopening September would not have posted it. An
//! entry by hand, or the same money on a second packet, would be counted
//! twice by the next rebuild with that month open, because the event is
//! still in the log.
//!
//! So this door takes the event's id and nothing about the money. It
//! reads the event from `audit_log` and runs the live projector's own
//! projection and post on it, which makes the fact and the entry the
//! rebuild's: same id, same date, same lines. It writes only what the log
//! already owes the books.

use boss_core::event::Event;
use boss_core::publisher::EventStamp;
use serde::Deserialize;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::error::LedgerError;
use crate::live_facts::{project_live, record_and_post_in_tx};
use crate::postgres::owning_period_kind;
use crate::rebuild_facts::{ProjectedFact, ProjectionRules};

/// Longest reason the door records: it rides the event, and a record
/// that grows with its input is bounded at the door.
pub const MAX_REASON_BYTES: usize = 2000;

/// The logged event and why its fact is posted now. Nothing else: the
/// log decides the money, and the caller is the one that signs, so a
/// body that claims more is refused.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PostLoggedEvent {
    pub event_id: Uuid,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PostOutcome {
    /// Each fact written with its entry, and the event that says so, in
    /// one commit.
    Posted(Vec<(Uuid, ProjectedFact)>),
    /// Nothing was written.
    Refused(PostRefusal),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PostRefusal {
    #[error("posting a logged event needs a non-empty reason")]
    EmptyReason,
    #[error("the reason is {0} bytes; the door records at most {MAX_REASON_BYTES}")]
    ReasonTooLong(usize),
    #[error("audit_log holds no event with that id")]
    NoSuchEvent,
    #[error("no projection rule turns that event into a fact")]
    NotProjected,
    /// A rule matches and the payload cannot give it a fact. The event is
    /// immutable and a rebuild makes no fact of it either.
    #[error("{0}")]
    Unprojectable(String),
    /// Two events give one fact, and a rebuild keeps the first in log
    /// order. Posting the later one would put its amounts on the books
    /// until the next rebuild changed them.
    #[error(
        "event {0} gives the same fact and comes first in the log, so a rebuild takes its values; post that one"
    )]
    LaterEvent(Uuid),
    #[error("fact {0} already stands, with its journal entry")]
    AlreadyPosted(Uuid),
    /// A rebuild that ran while the month was locked records the fact
    /// alone; the next journal rebuild posts it.
    #[error("fact {0} already stands and has no journal entry; a ledger rebuild posts it")]
    StandsUnposted(Uuid),
    #[error("fact {0} already stands, retired: {1}")]
    Retired(Uuid, String),
}

/// Read the event from the log, post every fact it owes, and record who
/// asked and why, in one transaction. Committed only on
/// [`PostOutcome::Posted`]; a refusal or an error, a locked month among
/// them, leaves the books as they were.
pub async fn post_logged_event(
    pool: &PgPool,
    req: &PostLoggedEvent,
    stamp: &EventStamp,
) -> Result<PostOutcome, LedgerError> {
    let refused = |r| Ok(PostOutcome::Refused(r));
    if req.reason.trim().is_empty() {
        return refused(PostRefusal::EmptyReason);
    }
    if req.reason.len() > MAX_REASON_BYTES {
        return refused(PostRefusal::ReasonTooLong(req.reason.len()));
    }
    let mut tx = pool.begin().await.map_err(storage)?;
    let Some(event) = logged_event(&mut tx, req.event_id).await? else {
        return refused(PostRefusal::NoSuchEvent);
    };
    let rules = ProjectionRules::load_in_tx(&mut tx).await?;
    let owed: Vec<ProjectedFact> = match project_live(&rules, &event).into_iter().collect() {
        Ok(owed) => owed,
        Err(e) => return refused(PostRefusal::Unprojectable(e.to_string())),
    };

    let mut posted = Vec::new();
    let mut standing = None;
    for fact in owed {
        hold_owning_period(&mut tx, &fact).await?;
        let recorded = record_and_post_in_tx(&mut tx, &fact).await?;
        if recorded.inserted {
            if let Some(first) = earlier_giver(&mut tx, &rules, req.event_id, &fact).await? {
                return refused(PostRefusal::LaterEvent(first));
            }
            posted.push((recorded.id, fact));
        } else {
            standing.get_or_insert(recorded.id);
        }
    }
    if posted.is_empty() {
        return refused(match standing {
            Some(id) => standing_as(&mut tx, id).await?,
            None => PostRefusal::NotProjected,
        });
    }

    let facts: Vec<_> = posted
        .iter()
        .map(|(id, f)| {
            serde_json::json!({
                "fact_id": id,
                "kind": f.fact_kind,
                "source_table": f.source_table,
                "source_id": f.source_id,
                "happened_on": f.happened_on,
            })
        })
        .collect();
    crate::events::record_ledger_event_in_tx(
        &mut tx,
        stamp,
        "ledger.fact.posted_from_log",
        serde_json::json!({
            "event_id": req.event_id,
            "reason": req.reason,
            "facts": facts,
        }),
    )
    .await?;
    tx.commit().await.map_err(storage)?;
    Ok(PostOutcome::Posted(posted))
}

fn storage(e: sqlx::Error) -> LedgerError {
    LedgerError::Storage(e.to_string())
}

/// The event as the log holds it: the columns the rebuild projects from.
type LoggedRow = (
    Uuid,
    chrono::DateTime<chrono::Utc>,
    String,
    String,
    serde_json::Value,
);

fn event_of((id, timestamp, source, kind, payload): LoggedRow) -> Event {
    Event {
        id,
        timestamp,
        source,
        kind,
        payload,
    }
}

async fn logged_event(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<Option<Event>, LedgerError> {
    let row: Option<LoggedRow> = sqlx::query_as(
        "SELECT event_id, timestamp, source, kind, payload FROM audit_log WHERE event_id = $1",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(storage)?;
    Ok(row.map(event_of))
}

/// The first event before this one in the log that gives the same fact.
/// The rows are narrowed in SQL by the rule's source id and judged by the
/// projection itself, so "the same fact" has the rebuild's meaning.
async fn earlier_giver(
    tx: &mut Transaction<'_, Postgres>,
    rules: &ProjectionRules,
    event_id: Uuid,
    fact: &ProjectedFact,
) -> Result<Option<Uuid>, LedgerError> {
    for rule in rules.giving(&fact.fact_kind) {
        let path: Vec<String> = rule
            .source_id_path
            .split('/')
            .skip(1)
            .map(|key| key.replace("~1", "/").replace("~0", "~"))
            .collect();
        // A top-level key is asked for by `->>`, which the log's
        // expression indexes answer (job_id, id); `#>>` reads every event
        // of the kind, 134,147 for step.done.task on 2026-12-16.
        let (at, key) = match path.as_slice() {
            [key] => ("payload->>$2[1]", std::slice::from_ref(key)),
            keys => ("payload #>> $2", keys),
        };
        let rows: Vec<LoggedRow> = sqlx::query_as(&format!(
            "SELECT event_id, timestamp, source, kind, payload FROM audit_log \
             WHERE kind = $1 AND {at} = $3 \
               AND id < (SELECT id FROM audit_log WHERE event_id = $4) \
             ORDER BY id"
        ))
        .bind(&rule.event_kind)
        .bind(key)
        .bind(&fact.source_id)
        .bind(event_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(storage)?;
        let first = rows.into_iter().map(event_of).find(|e| {
            project_live(rules, e).into_iter().flatten().any(|p| {
                (&p.fact_kind, &p.source_table, &p.source_id)
                    == (&fact.fact_kind, &fact.source_table, &fact.source_id)
            })
        });
        if let Some(first) = first {
            return Ok(Some(first.id));
        }
    }
    Ok(None)
}

/// Hold the period the fact falls in until this transaction ends, so a
/// lock being taken now is waited for and one asked for later waits. The
/// post below judges the status; without the hold it can read `open`,
/// wait on the entry's foreign key while the lock commits, and land an
/// entry in a month whose checksum is already taken. No row means no
/// period yet, and the post creates it.
async fn hold_owning_period(
    tx: &mut Transaction<'_, Postgres>,
    fact: &ProjectedFact,
) -> Result<(), LedgerError> {
    sqlx::query(
        "SELECT 1 FROM gl_periods \
         WHERE kind = $1 AND $2 BETWEEN starts_on AND ends_on FOR SHARE",
    )
    .bind(owning_period_kind(&fact.fact_kind))
    .bind(fact.happened_on)
    .execute(&mut **tx)
    .await
    .map_err(storage)?;
    Ok(())
}

/// What a fact that was already there stands as.
async fn standing_as(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<PostRefusal, LedgerError> {
    let (retired, posted): (Option<String>, bool) = sqlx::query_as(
        "SELECT supersede_reason, \
                EXISTS (SELECT 1 FROM gl_journal_entries e WHERE e.fact_id = f.id) \
         FROM financial_facts f WHERE f.id = $1",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(storage)?;
    Ok(match (retired, posted) {
        (Some(reason), _) => PostRefusal::Retired(id, reason),
        (None, true) => PostRefusal::AlreadyPosted(id),
        (None, false) => PostRefusal::StandsUnposted(id),
    })
}
