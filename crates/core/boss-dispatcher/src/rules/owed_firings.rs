//! Clock days a scheduled rule is still owed (backlog 14d4b4ca).
//!
//! AN UNREAD GUARD IS NOT A "NO". A day rule's `when` asks other
//! services, and a clock day comes once. When the question cannot be
//! answered, the day is written here and the schedule runner asks again
//! until it is answered or [`OWED_BOUND_HOURS`] pass. Before this the rule
//! was skipped and the day saved as done, so a jobs API that was down at
//! the moment of catch-up cost a weekly rule its week.
//!
//! ONLY WHAT WAS NEVER TRIED IS OWED. A rule is owed when its guard or an
//! argument could not be evaluated, which is before any handler ran. A
//! handler that failed is not: a spawn is not idempotent, and a failed one
//! may have landed.

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use sqlx::PgPool;

use super::firings::RETENTION_DAYS;

/// How long a day stays owed. Past a day, the daily rules' next firing is
/// due anyway, and an outage that long has alarms of its own.
pub const OWED_BOUND_HOURS: i64 = 24;

/// How often the runner asks again.
pub const RETRY_EVERY_SECONDS: i64 = 60;

/// One rule's firing for one clock day, not yet decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owed {
    pub rule: String,
    pub day: NaiveDate,
    pub owed_since: DateTime<Utc>,
    /// Why the rule could not be judged, in the evaluator's own words.
    pub reason: String,
    /// When the runner gave up. `None` while it still tries.
    pub lost_at: Option<DateTime<Utc>>,
}

/// Where owed firings are kept. A port, so the runner's tests need no
/// database.
#[async_trait]
pub trait OwedFirings: Send + Sync {
    /// Every owed and lost row, oldest day first.
    async fn load(&self) -> Result<Vec<Owed>, String>;
    /// Record a day as owed. A day already owed keeps its first row, so a
    /// re-fired catch-up cannot extend the bound. A LOST row is replaced:
    /// a clock reset brings the same day round again, and it is owed anew.
    async fn owe(&self, owed: &Owed) -> Result<(), String>;
    /// Give a day up: the row stays, saying when and why.
    async fn lose(&self, owed: &Owed) -> Result<(), String>;
    /// Take a day off the list. True when this call removed it.
    async fn settle(&self, rule: &str, day: NaiveDate) -> Result<bool, String>;
}

/// Postgres adapter over the dispatcher's own pool.
pub struct PgOwedFirings {
    pool: PgPool,
}

impl PgOwedFirings {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

type Row = (
    String,
    NaiveDate,
    DateTime<Utc>,
    String,
    Option<DateTime<Utc>>,
);

#[async_trait]
impl OwedFirings for PgOwedFirings {
    async fn load(&self) -> Result<Vec<Owed>, String> {
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT rule_name, sim_day, owed_since, reason, lost_at \
             FROM dispatcher_owed_firings ORDER BY sim_day, rule_name COLLATE \"C\"",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("reading dispatcher_owed_firings: {e}"))?;
        Ok(rows
            .into_iter()
            .map(|(rule, day, owed_since, reason, lost_at)| Owed {
                rule,
                day,
                owed_since,
                reason,
                lost_at,
            })
            .collect())
    }

    async fn owe(&self, owed: &Owed) -> Result<(), String> {
        sqlx::query(
            "INSERT INTO dispatcher_owed_firings (rule_name, sim_day, owed_since, reason) \
             VALUES ($1, $2, $3, $4) ON CONFLICT (rule_name, sim_day) DO UPDATE \
             SET owed_since = EXCLUDED.owed_since, reason = EXCLUDED.reason, lost_at = NULL \
             WHERE dispatcher_owed_firings.lost_at IS NOT NULL",
        )
        .bind(&owed.rule)
        .bind(owed.day)
        .bind(owed.owed_since)
        .bind(&owed.reason)
        .execute(&self.pool)
        .await
        .map(|_| ())
        .map_err(|e| format!("recording an owed firing: {e}"))
    }

    async fn lose(&self, owed: &Owed) -> Result<(), String> {
        sqlx::query(
            "UPDATE dispatcher_owed_firings SET lost_at = $3, reason = $4 \
             WHERE rule_name = $1 AND sim_day = $2",
        )
        .bind(&owed.rule)
        .bind(owed.day)
        .bind(owed.lost_at)
        .bind(&owed.reason)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("recording a lost firing: {e}"))?;
        // Lost rows are kept as long as the firings they stand beside,
        // measured from the one being given up.
        sqlx::query(
            "DELETE FROM dispatcher_owed_firings \
             WHERE lost_at < $1::timestamptz - make_interval(days => $2)",
        )
        .bind(owed.lost_at)
        .bind(i32::try_from(RETENTION_DAYS).unwrap_or(i32::MAX))
        .execute(&self.pool)
        .await
        .map(|_| ())
        .map_err(|e| format!("pruning lost firings: {e}"))
    }

    async fn settle(&self, rule: &str, day: NaiveDate) -> Result<bool, String> {
        sqlx::query("DELETE FROM dispatcher_owed_firings WHERE rule_name = $1 AND sim_day = $2")
            .bind(rule)
            .bind(day)
            .execute(&self.pool)
            .await
            .map(|done| done.rows_affected() == 1)
            .map_err(|e| format!("settling an owed firing: {e}"))
    }
}

/// The list in memory, held to the Postgres adapter's answers by
/// `tests/the_adapters_agree_on_the_owed_firings_pg.rs`.
#[derive(Default)]
pub struct InMemoryOwed(tokio::sync::Mutex<Vec<Owed>>);

#[async_trait]
impl OwedFirings for InMemoryOwed {
    async fn load(&self) -> Result<Vec<Owed>, String> {
        let mut rows = self.0.lock().await.clone();
        rows.sort_by(|a, b| (a.day, &a.rule).cmp(&(b.day, &b.rule)));
        Ok(rows)
    }

    async fn owe(&self, owed: &Owed) -> Result<(), String> {
        let mut rows = self.0.lock().await;
        rows.retain(|o| o.lost_at.is_none() || o.rule != owed.rule || o.day != owed.day);
        if !rows
            .iter()
            .any(|o| o.rule == owed.rule && o.day == owed.day)
        {
            rows.push(Owed {
                lost_at: None,
                ..owed.clone()
            });
        }
        Ok(())
    }

    async fn lose(&self, owed: &Owed) -> Result<(), String> {
        let mut rows = self.0.lock().await;
        for row in rows.iter_mut() {
            if row.rule == owed.rule && row.day == owed.day {
                row.lost_at = owed.lost_at;
                row.reason.clone_from(&owed.reason);
            }
        }
        if let Some(lost_at) = owed.lost_at {
            let cutoff = lost_at - chrono::Duration::days(RETENTION_DAYS);
            rows.retain(|o| o.lost_at.is_none_or(|at| at >= cutoff));
        }
        Ok(())
    }

    async fn settle(&self, rule: &str, day: NaiveDate) -> Result<bool, String> {
        let mut rows = self.0.lock().await;
        let before = rows.len();
        rows.retain(|o| !(o.rule == rule && o.day == day));
        Ok(rows.len() < before)
    }
}

/// PURE: each schedule row with the newest day its rule still owes or
/// lost, as `owed`: null when there is none, and null beside `owed_why`
/// when the record could not be read.
pub fn with_owed(
    mut views: Vec<serde_json::Value>,
    owed: &Result<Vec<Owed>, String>,
) -> Vec<serde_json::Value> {
    for view in &mut views {
        let newest = owed.as_ref().ok().and_then(|all| {
            all.iter()
                .filter(|o| view["name"] == o.rule.as_str())
                .max_by_key(|o| o.day)
        });
        view["owed"] = newest.map_or(serde_json::Value::Null, |o| {
            serde_json::json!({
                "day": o.day,
                "since": o.owed_since,
                "reason": o.reason,
                "lost_at": o.lost_at,
            })
        });
        view["owed_why"] = owed.as_ref().err().map_or(serde_json::Value::Null, |e| {
            format!("the owed firings could not be read: {e}").into()
        });
    }
    views
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_schedule_shows_the_newest_owed_day_or_why_it_cannot() {
        let views = || {
            vec![
                serde_json::json!({"name": "weekly"}),
                serde_json::json!({"name": "daily"}),
            ]
        };
        let row = |day: &str, lost_at: Option<DateTime<Utc>>| Owed {
            rule: "weekly".into(),
            day: day.parse().unwrap(),
            owed_since: DateTime::UNIX_EPOCH,
            reason: "the jobs API did not answer".into(),
            lost_at,
        };
        let shown = with_owed(
            views(),
            &Ok(vec![
                row("2026-12-21", Some(DateTime::UNIX_EPOCH)),
                row("2026-12-14", None),
            ]),
        );
        assert_eq!(shown[0]["owed"]["day"], "2026-12-21");
        assert_eq!(shown[0]["owed"]["reason"], "the jobs API did not answer");
        assert!(!shown[0]["owed"]["lost_at"].is_null());
        assert!(shown[0]["owed_why"].is_null());
        assert!(shown[1]["owed"].is_null() && shown[1]["owed_why"].is_null());

        let unread = with_owed(views(), &Err("connection refused".into()));
        assert!(unread[1]["owed"].is_null());
        assert!(
            unread[1]["owed_why"]
                .as_str()
                .is_some_and(|w| w.contains("connection refused"))
        );
    }
}
