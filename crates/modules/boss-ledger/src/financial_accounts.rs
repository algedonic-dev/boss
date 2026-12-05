//! Financial accounts — money the company holds OUTSIDE BOSS, as the
//! world states it: the Stripe balance today, a bank account when a
//! bank sensor exists (design 02894662, backlog e955e8e9 — Algedonic's
//! first product outcome, David 2026-11-18: "a live Financial Accounts
//! view in the Finance station that shows our available Stripe
//! balance").
//!
//! THE VIEW IS A PROJECTION. A balance read observes the company and
//! changes nothing, so it is a sensor reading in `sensor_readings`
//! (a GAUGE: `boss_jobs::sensors::GAUGE_SOURCES`), never an audit event
//! (David, 2026-09-16: "sensors record data that don't flow into the
//! audit_log"). A [`FinancialAccount`] is [`project`] of the newest
//! reading and the sensor's poll book-keeping — a pure function, so the
//! page and the probe read the same answer from the same record.
//!
//! A TROUBLED READING LOOKS TROUBLED (CLAUDE.md §Diagnosis). A figure
//! older than twice the sensor's period is `stale`; a sensor whose last
//! poll read nothing — the key revoked, or lacking `balance: read` — is
//! `unreadable`, naming the alarm that says why. Neither is ever drawn
//! as a zero: an account with no reading has no balances, and says so.
//!
//! HEXAGONAL. This module is the domain: types, the projection, the
//! read port [`FinancialAccounts`] and its in-memory adapter. The
//! production adapter that reads the jobs API's sensor door is
//! `crate::financial_accounts_sensors`, which imports this module and
//! is never imported by it.
//!
//! NOT IN THIS SLICE: the book's figure. The live chart names 1010
//! "Cash in Transit" and its balance is an open policy call (5c1c435d),
//! so the join of observed and booked balances is slice 2.

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

/// The sensor sources that ARE financial accounts, with the provider
/// and the label the Finance station draws. A bank account is a second
/// row here the day a bank sensor exists.
pub const ACCOUNT_SOURCES: &[AccountSource] = &[AccountSource {
    source: "stripe-balance",
    provider: "stripe",
    label: "Stripe balance",
}];

/// How much later than the newest reading the last poll may be and
/// still count as the poll that took it. A gauge's reading is dated by
/// the instant the SOURCE stated it (Stripe's `Date`, to the second),
/// and the poll by its firing, so a good poll's two instants differ by
/// the request's own latency and the second's truncation; a poll that
/// read nothing is a whole period later than the last good reading.
pub const POLL_SLACK: Duration = Duration::minutes(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccountSource {
    pub source: &'static str,
    pub provider: &'static str,
    pub label: &'static str,
}

/// The [`AccountSource`] a sensor source is, if it is one.
pub fn account_source(source: &str) -> Option<&'static AccountSource> {
    ACCOUNT_SOURCES.iter().find(|a| a.source == source)
}

/// One currency of one account, in its smallest unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Balance {
    pub currency: String,
    pub available_cents: i64,
    pub pending_cents: i64,
}

/// One account as the Finance station draws it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinancialAccount {
    /// The sensor's id — `stripe-balance`.
    pub id: String,
    pub provider: String,
    pub label: String,
    /// Every currency the newest reading states, in its order. Empty
    /// when there is no readable reading — never a row of zeros.
    pub balances: Vec<Balance>,
    /// When the source stated the newest reading.
    pub observed_at: Option<DateTime<Utc>>,
    /// When the sensor was last polled, good or not.
    pub polled_at: Option<DateTime<Utc>>,
    /// No reading newer than twice the sensor's period.
    pub stale: bool,
    /// Why the figure cannot be trusted as current, when it cannot:
    /// the last poll read nothing, or the newest reading is no balance.
    pub unreadable: Option<String>,
}

/// The newest reading of a gauge, as the projection takes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LatestReading {
    pub observed_at: DateTime<Utc>,
    pub payload: Json,
}

/// What the projection needs of one balance sensor: its registry row's
/// period and last poll, and its newest reading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GaugeState {
    pub sensor_id: String,
    pub source: &'static AccountSource,
    pub every_minutes: i64,
    pub last_polled_at: Option<DateTime<Utc>>,
    pub latest: Option<LatestReading>,
}

/// The balances one reading's payload states — `available` and
/// `pending`, each `[{currency, amount_cents}]` — merged by currency in
/// the order they first appear. `None` when the payload is no balance.
fn balances(payload: &Json) -> Option<Vec<Balance>> {
    let list = |field: &str| -> Option<Vec<(String, i64)>> {
        payload
            .get(field)?
            .as_array()?
            .iter()
            .map(|e| {
                Some((
                    e.get("currency")?.as_str()?.to_string(),
                    e.get("amount_cents")?.as_i64()?,
                ))
            })
            .collect()
    };
    let available = list("available")?;
    let pending = list("pending")?;
    let out = available.iter().chain(pending.iter()).fold(
        Vec::<Balance>::new(),
        |mut acc, (currency, _)| {
            if !acc.iter().any(|b| &b.currency == currency) {
                let sum = |l: &[(String, i64)]| {
                    l.iter()
                        .filter(|(c, _)| c == currency)
                        .map(|(_, a)| a)
                        .sum()
                };
                acc.push(Balance {
                    currency: currency.clone(),
                    available_cents: sum(&available),
                    pending_cents: sum(&pending),
                });
            }
            acc
        },
    );
    Some(out)
}

/// One account at `now`, from its sensor's state. Pure.
pub fn project(g: &GaugeState, now: DateTime<Utc>) -> FinancialAccount {
    let observed_at = g.latest.as_ref().map(|r| r.observed_at);
    // Only an affirmative flag establishes that this is the company's
    // Stripe balance. Keep the observation time even when amounts are withheld.
    let mode_issue = g.latest.as_ref().and_then(|reading| {
        if g.source.provider != "stripe" {
            return None;
        }
        match reading.payload.get("livemode").and_then(Json::as_bool) {
            Some(true) => None,
            Some(false) => Some("The Stripe reading is marked as test mode."),
            None => Some("The Stripe reading has no valid live mode flag."),
        }
    });
    let stated = g
        .latest
        .as_ref()
        .filter(|_| mode_issue.is_none())
        .map(|r| balances(&r.payload));
    let stale =
        observed_at.is_none_or(|at| now - at > Duration::minutes(2 * g.every_minutes.max(0)));
    let alarm = format!("sensor_unreadable:{}", g.sensor_id);
    let last_poll_read_nothing = match (g.last_polled_at, observed_at) {
        (Some(polled), Some(seen)) => polled - seen >= POLL_SLACK,
        (Some(_), None) => true,
        (None, _) => false,
    };
    let unreadable = if last_poll_read_nothing {
        Some(format!(
            "the last poll{} read no balance; the alarm {alarm} says why",
            g.last_polled_at
                .map(|p| format!(" at {}", p.to_rfc3339()))
                .unwrap_or_default()
        ))
    } else if let Some(reason) = mode_issue {
        Some(reason.to_string())
    } else if matches!(stated, Some(None)) {
        Some(format!(
            "the newest reading of {} is not a balance (no available and pending lists)",
            g.sensor_id
        ))
    } else {
        None
    };
    FinancialAccount {
        id: g.sensor_id.clone(),
        provider: g.source.provider.to_string(),
        label: g.source.label.to_string(),
        balances: stated.flatten().unwrap_or_default(),
        observed_at,
        polled_at: g.last_polled_at,
        stale,
        unreadable,
    }
}

/// Why the accounts cannot be read at all — distinct from an account
/// that reads as troubled, which is an answer.
#[derive(Debug, thiserror::Error)]
pub enum FinancialAccountsError {
    /// The record the accounts are projected from did not answer.
    #[error("the sensor record is unreachable: {0}")]
    Unreachable(String),
    /// It answered something that is not the record's shape.
    #[error("the sensor record answered a malformed body: {0}")]
    Malformed(String),
}

/// The read port: every financial account, projected at `now`, ordered
/// by id.
#[async_trait]
pub trait FinancialAccounts: Send + Sync {
    async fn accounts(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<FinancialAccount>, FinancialAccountsError>;
}

/// The in-memory adapter: the gauges' states, set by the caller.
#[derive(Debug, Clone, Default)]
pub struct InMemoryFinancialAccounts {
    gauges: Vec<GaugeState>,
}

impl InMemoryFinancialAccounts {
    pub fn new(gauges: Vec<GaugeState>) -> Self {
        Self { gauges }
    }
}

#[async_trait]
impl FinancialAccounts for InMemoryFinancialAccounts {
    async fn accounts(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<FinancialAccount>, FinancialAccountsError> {
        let mut out: Vec<FinancialAccount> = self.gauges.iter().map(|g| project(g, now)).collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn stripe() -> &'static AccountSource {
        account_source("stripe-balance").expect("stripe-balance is an account source")
    }

    fn payload() -> Json {
        json!({
            "available": [{"currency": "usd", "amount_cents": 123_456},
                          {"currency": "eur", "amount_cents": 7_000}],
            "pending": [{"currency": "usd", "amount_cents": 4_200}],
            "livemode": true
        })
    }

    fn gauge(polled: Option<&str>, seen: Option<&str>, payload: Json) -> GaugeState {
        GaugeState {
            sensor_id: "stripe-balance".into(),
            source: stripe(),
            every_minutes: 15,
            last_polled_at: polled.map(at),
            latest: seen.map(|s| LatestReading {
                observed_at: at(s),
                payload,
            }),
        }
    }

    #[test]
    fn a_fresh_reading_is_the_balance_by_currency_available_and_pending() {
        let a = project(
            &gauge(
                Some("2026-11-18T02:15:00Z"),
                Some("2026-11-18T02:15:01Z"),
                payload(),
            ),
            at("2026-11-18T02:20:00Z"),
        );
        assert_eq!(
            a,
            FinancialAccount {
                id: "stripe-balance".into(),
                provider: "stripe".into(),
                label: "Stripe balance".into(),
                balances: vec![
                    Balance {
                        currency: "usd".into(),
                        available_cents: 123_456,
                        pending_cents: 4_200
                    },
                    Balance {
                        currency: "eur".into(),
                        available_cents: 7_000,
                        pending_cents: 0
                    },
                ],
                observed_at: Some(at("2026-11-18T02:15:01Z")),
                polled_at: Some(at("2026-11-18T02:15:00Z")),
                stale: false,
                unreadable: None,
            }
        );
    }

    /// Stale is past TWICE the period — 30 minutes for a 15-minute
    /// sensor — and the figure stays beside the flag, so the page can
    /// say how old it is.
    #[test]
    fn a_reading_older_than_two_periods_is_stale_and_keeps_its_figure() {
        let g = gauge(
            Some("2026-11-18T02:00:00Z"),
            Some("2026-11-18T02:00:00Z"),
            payload(),
        );
        assert!(
            !project(&g, at("2026-11-18T02:30:00Z")).stale,
            "30 minutes is not past"
        );
        let a = project(&g, at("2026-11-18T02:30:01Z"));
        assert!(a.stale);
        assert_eq!(a.balances[0].available_cents, 123_456);
        assert_eq!(a.unreadable, None);
    }

    /// A poll that read nothing (marked, cursor unmoved) a period after
    /// the last good reading is UNREADABLE, naming the alarm — and the
    /// old figure is kept beside it, never replaced by a zero.
    #[test]
    fn a_poll_that_read_nothing_is_unreadable_naming_the_alarm() {
        let a = project(
            &gauge(
                Some("2026-11-18T02:30:00Z"),
                Some("2026-11-18T02:15:00Z"),
                payload(),
            ),
            at("2026-11-18T02:31:00Z"),
        );
        let why = a.unreadable.expect("unreadable");
        assert!(why.contains("sensor_unreadable:stripe-balance"), "{why}");
        assert!(!a.stale, "16 minutes old");
        assert_eq!(a.balances.len(), 2);

        // Polled, never read: unreadable, stale, and no balances at all.
        let a = project(
            &gauge(Some("2026-11-18T02:30:00Z"), None, payload()),
            at("2026-11-18T02:31:00Z"),
        );
        assert!(a.unreadable.is_some() && a.stale && a.balances.is_empty());
        // Never polled: stale, nothing to call unreadable yet.
        let a = project(&gauge(None, None, payload()), at("2026-11-18T02:31:00Z"));
        assert!(a.stale && a.unreadable.is_none() && a.balances.is_empty());
    }

    #[test]
    fn a_reading_that_is_no_balance_is_unreadable_never_zero() {
        let a = project(
            &gauge(
                Some("2026-11-18T02:15:00Z"),
                Some("2026-11-18T02:15:00Z"),
                json!({"available": [{"currency": "usd"}], "pending": [], "livemode": true}),
            ),
            at("2026-11-18T02:16:00Z"),
        );
        assert!(a.balances.is_empty());
        assert!(a.unreadable.unwrap().contains("not a balance"));
    }

    #[test]
    fn a_stripe_read_without_live_mode_evidence_withholds_the_amounts() {
        let mut missing = payload();
        missing.as_object_mut().unwrap().remove("livemode");
        for (reading, reason) in [
            (
                json!({
                    "available": [{"currency": "usd", "amount_cents": 50}],
                    "pending": [],
                    "livemode": false,
                }),
                "marked as test mode",
            ),
            (missing, "no valid live mode flag"),
            (
                json!({
                    "available": [{"currency": "usd", "amount_cents": 50}],
                    "pending": [],
                    "livemode": "true",
                }),
                "no valid live mode flag",
            ),
        ] {
            let mut gauge = gauge(
                Some("2026-11-18T02:15:00Z"),
                Some("2026-11-18T02:15:01Z"),
                reading,
            );
            let account = project(&gauge, at("2026-11-18T02:16:00Z"));
            assert!(account.balances.is_empty(), "{account:?}");
            assert!(
                account
                    .unreadable
                    .as_deref()
                    .is_some_and(|actual| actual.contains(reason)),
                "{account:?}"
            );
            assert_eq!(account.observed_at, Some(at("2026-11-18T02:15:01Z")));

            gauge.last_polled_at = Some(at("2026-11-18T02:30:00Z"));
            let failed_poll = project(&gauge, at("2026-11-18T02:31:00Z"));
            assert!(failed_poll.balances.is_empty(), "{failed_poll:?}");
            assert!(
                failed_poll
                    .unreadable
                    .as_deref()
                    .is_some_and(|actual| actual.contains("sensor_unreadable:stripe-balance")),
                "{failed_poll:?}"
            );
        }
    }

    #[tokio::test]
    async fn the_in_memory_adapter_projects_every_gauge_ordered_by_id() {
        let mut second = gauge(None, None, payload());
        second.sensor_id = "a-stripe-balance".into();
        let port = InMemoryFinancialAccounts::new(vec![
            gauge(
                Some("2026-11-18T02:15:00Z"),
                Some("2026-11-18T02:15:00Z"),
                payload(),
            ),
            second,
        ]);
        let got = port.accounts(at("2026-11-18T02:16:00Z")).await.unwrap();
        assert_eq!(
            got.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(),
            ["a-stripe-balance", "stripe-balance"]
        );
        assert!(!got[1].stale);
        assert!(account_source("stripe").is_none(), "charges are no account");
    }
}
