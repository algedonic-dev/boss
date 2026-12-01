use chrono::NaiveDate;
use sqlx::PgPool;

use super::statements::StatementLine;
use crate::error::LedgerError;
use crate::postgres::PERIOD_CLOSED_FACT;

/// Chart convention (docs/architecture-decisions.md §Finance &
/// ledger): COGS is the 5xxx expense accounts. Every other expense is
/// an operating expense, whatever its code, so none disappears.
const COGS_CODE_PREFIX: char = '5';

/// Where the period's activity is read from; what counts as income is
/// the same either way.
pub(super) enum Books {
    /// The `gl_account_daily` rollup the statements read.
    Rollup,
    /// The journal itself. A superseded fact drops its entries at once
    /// and leaves the rollup as it was until the next rebuild, and a
    /// filed amount is never recomputed.
    Journal,
}

/// What the company earned between two dates, inclusive: the one
/// definition the income statement, the cash flow statement and the
/// income-tax filing share (backlog 164f6f4c). The first went by account
/// kind, the second by code prefix and the third by both.
///
/// Income is the activity on accounts of kind `revenue` and `expense`,
/// less the year-end closing entries: those move a year's balances to
/// retained earnings on its last day and are nobody's activity (backlog
/// f09d5a12). A closing entry is the entry of a `finance.period.closed`
/// fact, the mark [`crate::postgres::owning_period_kind`] goes by too,
/// so a rebuild cannot change which entries these are. The balance
/// statements keep them.
pub(super) struct Income {
    pub revenue: Vec<StatementLine>,
    pub cogs: Vec<StatementLine>,
    pub operating_expenses: Vec<StatementLine>,
    pub revenue_cents: i64,
    pub cogs_cents: i64,
    pub gross_profit_cents: i64,
    pub operating_expenses_cents: i64,
    pub net_cents: i64,
}

impl Income {
    pub(super) async fn read(
        pool: &PgPool,
        books: Books,
        from: NaiveDate,
        to: NaiveDate,
    ) -> Result<Self, LedgerError> {
        let activity = match books {
            Books::Rollup => "gl_account_daily d WHERE d.posted_on",
            Books::Journal => {
                "gl_journal_lines d \
                 JOIN gl_journal_entries e ON e.id = d.journal_entry_id WHERE e.posted_on"
            }
        };
        // An account's net credit, with the closing lines taken back
        // out; the amount is signed for the account's normal side.
        let rows: Vec<(String, String, String, i64)> = sqlx::query_as(&format!(
            "SELECT a.code, a.name, a.kind, \
                    (CASE a.kind WHEN 'revenue' THEN SUM(n.cents) \
                                 ELSE -SUM(n.cents) END)::bigint \
             FROM (SELECT d.account_id, d.credit_cents - d.debit_cents AS cents \
                   FROM {activity} BETWEEN $1 AND $2 \
                   UNION ALL \
                   SELECT l.account_id, l.debit_cents - l.credit_cents \
                   FROM gl_journal_lines l \
                   JOIN gl_journal_entries e ON e.id = l.journal_entry_id \
                   JOIN financial_facts f ON f.id = e.fact_id \
                   WHERE f.kind = $3 AND e.posted_on BETWEEN $1 AND $2) n \
             JOIN gl_accounts a ON a.id = n.account_id \
             WHERE a.kind IN ('revenue', 'expense') \
             GROUP BY a.code, a.name, a.kind \
             HAVING SUM(n.cents) <> 0 \
             ORDER BY a.code"
        ))
        .bind(from)
        .bind(to)
        .bind(PERIOD_CLOSED_FACT)
        .fetch_all(pool)
        .await
        .map_err(|e| LedgerError::Storage(e.to_string()))?;

        let (mut revenue, mut cogs, mut operating_expenses) = (vec![], vec![], vec![]);
        for (account_code, account_name, kind, amount_cents) in rows {
            let section = match kind.as_str() {
                "revenue" => &mut revenue,
                _ if account_code.starts_with(COGS_CODE_PREFIX) => &mut cogs,
                _ => &mut operating_expenses,
            };
            section.push(StatementLine {
                account_code,
                account_name,
                amount_cents,
            });
        }

        let out_of_range = || LedgerError::Storage("an income total is out of range".to_string());
        let total = |lines: &[StatementLine]| {
            lines
                .iter()
                .try_fold(0i64, |sum, line| sum.checked_add(line.amount_cents))
                .ok_or_else(out_of_range)
        };
        let revenue_cents = total(&revenue)?;
        let cogs_cents = total(&cogs)?;
        let operating_expenses_cents = total(&operating_expenses)?;
        let gross_profit_cents = revenue_cents
            .checked_sub(cogs_cents)
            .ok_or_else(out_of_range)?;
        let net_cents = gross_profit_cents
            .checked_sub(operating_expenses_cents)
            .ok_or_else(out_of_range)?;
        Ok(Self {
            revenue,
            cogs,
            operating_expenses,
            revenue_cents,
            cogs_cents,
            gross_profit_cents,
            operating_expenses_cents,
            net_cents,
        })
    }
}
