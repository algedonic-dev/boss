//! The third Stripe source for `sensor.poll`, and the first GAUGE
//! (design 02894662, backlog e955e8e9 — Algedonic's first product
//! outcome, David 2026-11-18: "a live Financial Accounts view in the
//! Finance station that shows our available Stripe balance"):
//! `GET /v1/balance`, ONE reading per poll — the account's available
//! and pending balance by currency at the moment Stripe answered. A
//! sensor row with `source = "stripe-balance"` selects this adapter;
//! the credential is the same restricted read-only key the charges and
//! payouts sources send (`stripe-restricted-read`), which needs
//! `balance: read` (David confirmed it reads the balance, Q1).
//!
//! A GAUGE, NOT AN EVENT. A charge or a payout HAPPENED and opens a
//! packet; a balance IS, at an instant, and opens none — `GAUGE_SOURCES`
//! in `boss_jobs::sensors::types`, which the poll handler reads to
//! record, mark and open nothing. Its reader is boss-ledger's
//! `FinancialAccounts`, a projection of the newest reading.
//!
//! WHAT THE READING IS. `external_id = balance@<instant>` and
//! `observed_at = <instant>`, where the instant is the response's own
//! `Date` header — the moment the SOURCE stated the balance, to the
//! second, as the module's readings are dated by the instant the source
//! gives (a charge by its `created`, a payout by its `arrival_date`).
//! Not the dispatcher's clock: a handler stamps its firing, never a
//! wall read (no-wallclock rule 3, backlog 2b03a2df), and the balance
//! object itself carries no timestamp. The payload is `available` and
//! `pending`, each `[{currency, amount_cents}]` exactly as Stripe lists
//! them, plus `livemode` — nothing else of the response. Connect
//! reserves and `instant_available` are left out: Algedonic has neither
//! Connect accounts nor instant payouts (design §4).
//!
//! `since` is ignored. A gauge has no history to page — every read is
//! the whole state — and a second poll inside one second dedups on the
//! external id at the readings door.
//!
//! ERRORS. 401 and 403 are UNREADABLE (the key is wrong, revoked, or
//! lacks `balance: read`, named so the alarm `sensor_unreadable:<id>`
//! says what to grant); a response without a readable `Date` or
//! without the two lists is TRANSIENT, as everything else is — the
//! charges source's two legs.

use async_trait::async_trait;
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value as Json, json};

use super::sensor_poll::{Described, Observation, SensorSource, SourceError};

/// The prefix of every balance reading's external id.
pub const BALANCE_READING_PREFIX: &str = "balance@";

pub struct StripeBalance {
    client: reqwest::Client,
    base: String,
}

impl StripeBalance {
    /// `base` is the API origin, e.g. `https://api.stripe.com`.
    pub fn new(base: impl Into<String>) -> Self {
        Self {
            client: reqwest::Client::new(),
            base: base.into().trim_end_matches('/').to_string(),
        }
    }
}

/// One balance list (`available` or `pending`) as the reading keeps
/// it: `[{currency, amount_cents}]` in Stripe's order. `None` when the
/// field is absent or an entry lacks either fact — a balance that
/// cannot be stated whole is not stated at all.
fn amounts(balance: &Json, field: &str) -> Option<Json> {
    balance
        .get(field)?
        .as_array()?
        .iter()
        .map(|e| {
            Some(json!({
                "currency": e.get("currency")?.as_str()?,
                "amount_cents": e.get("amount")?.as_i64()?,
            }))
        })
        .collect::<Option<Vec<_>>>()
        .map(Json::Array)
}

/// The balance object as one observation at `at` — `None` when it does
/// not carry both lists.
pub fn observation(balance: &Json, at: DateTime<Utc>) -> Option<Observation> {
    let available = amounts(balance, "available")?;
    let pending = amounts(balance, "pending")?;
    Some(Observation {
        external_id: format!(
            "{BALANCE_READING_PREFIX}{}",
            at.to_rfc3339_opts(SecondsFormat::Secs, true)
        ),
        observed_at: at,
        payload: json!({
            "available": available,
            "pending": pending,
            "livemode": balance.get("livemode").and_then(Json::as_bool).unwrap_or(false),
        }),
    })
}

#[async_trait]
impl SensorSource for StripeBalance {
    async fn read(
        &self,
        credential: &str,
        _since: Option<DateTime<Utc>>,
    ) -> Result<Vec<Observation>, SourceError> {
        let url = format!("{}/v1/balance", self.base);
        let resp = self
            .client
            .get(&url)
            .bearer_auth(credential)
            .send()
            .await
            .map_err(|e| SourceError::Transient(format!("GET {url}: {e}")))?;
        let status = resp.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(SourceError::Unreadable(format!(
                "stripe answered {status} to GET /v1/balance: the restricted key is wrong, \
                 revoked, or lacks balance: read"
            )));
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(SourceError::Transient(format!(
                "GET {url} returned {status}: {}",
                body.chars().take(300).collect::<String>()
            )));
        }
        let at = resp
            .headers()
            .get(reqwest::header::DATE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| DateTime::parse_from_rfc2822(v).ok())
            .map(|d| d.with_timezone(&Utc))
            .ok_or_else(|| {
                SourceError::Transient(format!(
                    "GET {url}: the answer carries no readable Date header, so the balance has \
                     no instant to be recorded at"
                ))
            })?;
        let body: Json = resp
            .json()
            .await
            .map_err(|e| SourceError::Transient(format!("GET {url}: not a balance: {e}")))?;
        let obs = observation(&body, at).ok_or_else(|| {
            SourceError::Transient(format!(
                "GET {url}: the answer is not a balance (no available and pending lists)"
            ))
        })?;
        Ok(vec![obs])
    }

    /// Never asked: a gauge's reading opens no packet, so the poll does
    /// not describe one. Answered all the same, because the port asks
    /// every source for it and a title is cheaper than a panic.
    fn describe(&self, payload: &Json) -> Described {
        Described {
            title: "Stripe balance".to_string(),
            metadata: json!({ "available": payload.get("available").cloned().unwrap_or(Json::Null) }),
        }
    }
}

/// The stub Stripe the tests speak to — shared with `sensor_poll`'s
/// tests, which run the real adapter through the handler.
#[cfg(test)]
pub(crate) mod stub {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// The instant the stub's `Date` header states: 2026-11-18T02:15:07Z.
    pub(crate) const STUB_DATE: &str = "Wed, 18 Nov 2026 02:15:07 GMT";

    /// The balance object as `GET /v1/balance` returns it, trimmed to
    /// the fields Stripe's API reference lists for an account without
    /// Connect (https://docs.stripe.com/api/balance/balance_object):
    /// `available` and `pending` as `[{amount, currency, source_types}]`
    /// in the smallest currency unit, `livemode`, `object`.
    pub(crate) fn balance() -> Json {
        json!({
            "object": "balance",
            "available": [
                {"amount": 123_456, "currency": "usd", "source_types": {"card": 123_456}},
                {"amount": 7_000, "currency": "eur", "source_types": {"card": 7_000}}
            ],
            "pending": [
                {"amount": 4_200, "currency": "usd", "source_types": {"card": 4_200}},
                {"amount": 0, "currency": "eur", "source_types": {"card": 0}}
            ],
            "livemode": true
        })
    }

    pub(crate) type Seen = Arc<Mutex<Vec<String>>>;

    /// A stub Stripe answering `/v1/balance` with `answer` (200 checks
    /// the key), `body` in place of [`balance`], and `date` as the
    /// `Date` header (`None` sends a header that does not parse).
    /// Every read's bearer is recorded.
    pub(crate) async fn stub_stripe(
        answer: u16,
        body: Option<Json>,
        date: Option<&'static str>,
    ) -> (String, Seen) {
        use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
        use axum::response::IntoResponse;
        use axum::{Json as AxJson, Router, routing::get};

        let seen: Seen = Default::default();
        let s = seen.clone();
        let app = Router::new().route(
            "/v1/balance",
            get(move |headers: HeaderMap| {
                let s = s.clone();
                let body = body.clone();
                async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    s.lock().unwrap().push(auth.clone());
                    let stamp = [(
                        header::DATE,
                        HeaderValue::from_static(date.unwrap_or("not a date")),
                    )];
                    if answer != 200 {
                        return (
                            StatusCode::from_u16(answer).unwrap(),
                            stamp,
                            AxJson(json!({"error": {}})),
                        )
                            .into_response();
                    }
                    if auth != "Bearer rk_test_good" {
                        return (
                            StatusCode::UNAUTHORIZED,
                            stamp,
                            AxJson(json!({"error": {"message": "Invalid API Key"}})),
                        )
                            .into_response();
                    }
                    (StatusCode::OK, stamp, AxJson(body.unwrap_or_else(balance))).into_response()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), seen)
    }
}

#[cfg(test)]
mod tests {
    use super::stub::{STUB_DATE, balance, stub_stripe};
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn a_balance_is_one_reading_of_both_lists_by_currency_at_its_instant() {
        let o = observation(&balance(), at("2026-11-18T02:15:07Z")).unwrap();
        assert_eq!(o.external_id, "balance@2026-11-18T02:15:07Z");
        assert_eq!(o.observed_at, at("2026-11-18T02:15:07Z"));
        assert_eq!(
            o.payload,
            json!({
                "available": [
                    {"currency": "usd", "amount_cents": 123_456},
                    {"currency": "eur", "amount_cents": 7_000}
                ],
                "pending": [
                    {"currency": "usd", "amount_cents": 4_200},
                    {"currency": "eur", "amount_cents": 0}
                ],
                "livemode": true,
            }),
            "available and pending as listed, plus livemode — no source_types"
        );
        assert!(observation(&json!({"available": []}), at("2026-11-18T02:15:07Z")).is_none());
        assert!(
            observation(
                &json!({"available": [{"currency": "usd"}], "pending": []}),
                at("2026-11-18T02:15:07Z")
            )
            .is_none(),
            "an amount missing is no balance, never a zero"
        );
    }

    #[tokio::test]
    async fn a_read_sends_the_key_as_bearer_and_dates_the_reading_by_the_answer() {
        let (base, seen) = stub_stripe(200, None, Some(STUB_DATE)).await;
        let since = Some(at("2026-01-01T00:00:00Z"));
        let obs = StripeBalance::new(base)
            .read("rk_test_good", since)
            .await
            .unwrap();
        assert_eq!(obs.len(), 1, "a gauge reads one state, whatever the cursor");
        assert_eq!(obs[0].external_id, "balance@2026-11-18T02:15:07Z");
        assert_eq!(obs[0].observed_at, at("2026-11-18T02:15:07Z"));
        assert_eq!(obs[0].payload["available"][0]["amount_cents"], 123_456);
        assert_eq!(*seen.lock().unwrap(), ["Bearer rk_test_good"]);
    }

    #[tokio::test]
    async fn a_401_or_403_is_unreadable_naming_balance_read_and_no_key() {
        let (base, _) = stub_stripe(200, None, Some(STUB_DATE)).await;
        match StripeBalance::new(base).read("rk_test_wrong", None).await {
            Err(SourceError::Unreadable(why)) => {
                assert!(why.contains("401"), "{why}");
                assert!(why.contains("balance: read"), "{why}");
                assert!(!why.contains("rk_test_wrong"), "{why}");
            }
            other => panic!("{other:?}"),
        }
        let (base, _) = stub_stripe(403, None, Some(STUB_DATE)).await;
        assert!(matches!(
            StripeBalance::new(base).read("k", None).await,
            Err(SourceError::Unreadable(_))
        ));
    }

    #[tokio::test]
    async fn a_5xx_an_unreachable_host_a_dateless_or_shapeless_answer_is_transient() {
        let (base, _) = stub_stripe(503, None, Some(STUB_DATE)).await;
        assert!(matches!(
            StripeBalance::new(base).read("k", None).await,
            Err(SourceError::Transient(_))
        ));
        assert!(matches!(
            StripeBalance::new("http://127.0.0.1:9")
                .read("k", None)
                .await,
            Err(SourceError::Transient(_))
        ));
        let (base, _) = stub_stripe(200, None, None).await;
        match StripeBalance::new(base).read("rk_test_good", None).await {
            Err(SourceError::Transient(why)) => assert!(why.contains("Date"), "{why}"),
            other => panic!("{other:?}"),
        }
        let (base, _) = stub_stripe(200, Some(json!({"object": "balance"})), Some(STUB_DATE)).await;
        assert!(matches!(
            StripeBalance::new(base).read("rk_test_good", None).await,
            Err(SourceError::Transient(_))
        ));
    }
}
