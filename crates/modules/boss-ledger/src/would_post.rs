//! Ask whether an event would post, and post nothing (design a62c9eac D1,
//! backlog 4aac7fa7).
//!
//! The live projector hears of a completed step after the fact, and a
//! refusal it would repeat is logged and acknowledged
//! ([`crate::live_facts`]). On 2026-12-16 the owner recorded money put in
//! on 2026-09-24, September was locked, the step completed, and nothing
//! was posted. This is the question to ask first.
//!
//! It is the live path run inside a transaction that is always rolled
//! back: the same projection and the same post, one savepoint per
//! matching rule where the live path takes one transaction, so a refusal
//! here is the refusal there, in the same words. It is an answer about
//! now. A month locked between this read and the post still refuses it.

use boss_core::event::Event;
use serde::Serialize;
use sqlx::{Acquire, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::error::LedgerError;
use crate::live_facts::{project_live, record_and_post_in_tx};
use crate::rebuild_facts::ProjectionRules;

/// What the live path would do with the event now. Both lists empty: no
/// projection rule matches it, so it posts nothing and is refused nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WouldPost {
    pub facts: Vec<WouldPostFact>,
    pub refused: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WouldPostFact {
    pub fact_id: Uuid,
    pub kind: String,
    pub happened_on: chrono::NaiveDate,
    /// The fact is on record already, so the live path would write
    /// nothing. `lines` are then the entry it has, and none if it was
    /// retired or never posted.
    pub standing: bool,
    pub lines: Vec<WouldPostLine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, sqlx::FromRow)]
pub struct WouldPostLine {
    pub account_code: String,
    pub debit_cents: i64,
    pub credit_cents: i64,
}

/// Run the live path on `event` and undo it. `Err` is a check that could
/// not be made, never a refusal.
pub async fn would_post(pool: &PgPool, event: &Event) -> Result<WouldPost, LedgerError> {
    let mut answer = WouldPost {
        facts: Vec::new(),
        refused: Vec::new(),
    };
    let mut tx = pool.begin().await.map_err(storage)?;
    let rules = ProjectionRules::load_in_tx(&mut tx).await?;
    for projected in project_live(&rules, event) {
        let projected = match projected {
            Ok(projected) => projected,
            Err(e) => {
                answer.refused.push(e.to_string());
                continue;
            }
        };
        let mut one = tx.begin().await.map_err(storage)?;
        match record_and_post_in_tx(&mut one, &projected).await {
            Ok(recorded) => {
                let lines = settled_lines(&mut one, recorded.id).await?;
                one.commit().await.map_err(storage)?;
                answer.facts.push(WouldPostFact {
                    fact_id: recorded.id,
                    kind: projected.fact_kind,
                    happened_on: projected.happened_on,
                    standing: !recorded.inserted,
                    lines,
                });
            }
            Err(e @ LedgerError::Storage(_)) => return Err(e),
            Err(e) => {
                one.rollback().await.map_err(storage)?;
                answer.refused.push(e.to_string());
            }
        }
    }
    tx.rollback().await.map_err(storage)?;
    Ok(answer)
}

/// The fact's entry, once the checks the live path meets at commit have
/// run: the journal's balance trigger is deferred to a commit this
/// transaction never reaches.
async fn settled_lines(
    tx: &mut Transaction<'_, Postgres>,
    fact: Uuid,
) -> Result<Vec<WouldPostLine>, LedgerError> {
    for when in ["IMMEDIATE", "DEFERRED"] {
        sqlx::query(&format!("SET CONSTRAINTS ALL {when}"))
            .execute(&mut **tx)
            .await
            .map_err(storage)?;
    }
    sqlx::query_as(
        "SELECT a.code AS account_code, l.debit_cents, l.credit_cents \
         FROM gl_journal_entries e \
         JOIN gl_journal_lines l ON l.journal_entry_id = e.id \
         JOIN gl_accounts a ON a.id = l.account_id \
         WHERE e.fact_id = $1 ORDER BY l.sort_order",
    )
    .bind(fact)
    .fetch_all(&mut **tx)
    .await
    .map_err(storage)
}

fn storage(e: sqlx::Error) -> LedgerError {
    LedgerError::Storage(e.to_string())
}
