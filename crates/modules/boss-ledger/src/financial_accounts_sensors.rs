//! The production adapter for [`FinancialAccounts`]: the jobs API's
//! sensor door (design 02894662, backlog e955e8e9). Two reads, both
//! the registry's own: `GET /api/sensors` for every sensor whose source
//! is a financial account ([`account_source`]) with its period and last
//! poll, and `GET /api/sensors/{id}/readings/latest` for each one's
//! newest reading. Everything else is [`project`], the pure function the
//! in-memory adapter runs too.
//!
//! Signed as the ledger's own automation at the operator tier
//! ([`boss_policy_client::User::service`]) — the sensor door reads at
//! `can_read` — on the machine-token client, so the port's machine gate
//! sees the estate token. A refused or unreachable read is an ERROR,
//! never an empty list: an outage must not read as "no accounts".

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value as Json;

use crate::financial_accounts::{
    FinancialAccount, FinancialAccounts, FinancialAccountsError, GaugeState, LatestReading,
    account_source, project,
};

/// The registry row's fields the projection reads; the rest is ignored.
#[derive(Debug, Deserialize)]
struct SensorRow {
    id: String,
    source: String,
    every_minutes: i64,
    #[serde(default)]
    last_polled_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
struct Listing<T> {
    data: T,
}

pub struct SensorFinancialAccounts {
    base: String,
    http: boss_core::machine_token::Client,
    user: String,
}

impl SensorFinancialAccounts {
    /// `jobs_base` is the jobs API origin (`BOSS_JOBS_URL`).
    pub fn new(jobs_base: impl Into<String>) -> Result<Self, FinancialAccountsError> {
        Self::with_client(
            jobs_base,
            boss_core::machine_token::Client::build(reqwest::Client::builder())
                .map_err(|e| FinancialAccountsError::Unreachable(e.to_string()))?,
        )
    }

    /// [`Self::new`] on a given client (tests stamp a fixed token).
    pub fn with_client(
        jobs_base: impl Into<String>,
        http: boss_core::machine_token::Client,
    ) -> Result<Self, FinancialAccountsError> {
        let user = serde_json::to_string(&boss_policy_client::User::service("ledger"))
            .map_err(|e| FinancialAccountsError::Malformed(e.to_string()))?;
        Ok(Self {
            base: jobs_base.into().trim_end_matches('/').to_string(),
            http,
            user,
        })
    }

    async fn get<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
    ) -> Result<T, FinancialAccountsError> {
        let url = format!("{}{path}", self.base);
        let resp = self
            .http
            .get(&url)
            .header("x-boss-user", &self.user)
            .send()
            .await
            .map_err(|e| FinancialAccountsError::Unreachable(format!("GET {url}: {e}")))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(FinancialAccountsError::Unreachable(format!(
                "GET {url} returned {status}: {}",
                body.chars().take(300).collect::<String>()
            )));
        }
        resp.json()
            .await
            .map_err(|e| FinancialAccountsError::Malformed(format!("GET {url}: {e}")))
    }
}

#[async_trait]
impl FinancialAccounts for SensorFinancialAccounts {
    async fn accounts(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<FinancialAccount>, FinancialAccountsError> {
        let rows: Listing<Vec<SensorRow>> = self.get("/api/sensors").await?;
        let mut out = Vec::new();
        for row in rows.data {
            let Some(source) = account_source(&row.source) else {
                continue;
            };
            let latest: Listing<Option<Json>> = self
                .get(&format!("/api/sensors/{}/readings/latest", row.id))
                .await?;
            let latest = latest
                .data
                .map(serde_json::from_value::<LatestReading>)
                .transpose()
                .map_err(|e| {
                    FinancialAccountsError::Malformed(format!(
                        "the newest reading of {}: {e}",
                        row.id
                    ))
                })?;
            out.push(project(
                &GaugeState {
                    sensor_id: row.id,
                    source,
                    every_minutes: row.every_minutes,
                    last_polled_at: row.last_polled_at,
                    latest,
                },
                now,
            ));
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use axum::{Json as AxJson, Router, routing::get};
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    type Seen = Arc<Mutex<Vec<(String, String, String)>>>;

    /// A stub jobs API: the registry with a balance sensor and a charges
    /// sensor, and `latest` as the balance sensor's newest reading.
    /// `refuse` answers every read 503. Every read's path, signer and
    /// machine token is recorded.
    async fn stub_jobs(latest: Json, refuse: bool) -> (String, Seen) {
        let seen: Seen = Default::default();
        let record = |seen: &Seen, path: &str, h: &HeaderMap| {
            let get = |k: &str| {
                h.get(k)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string()
            };
            seen.lock().unwrap().push((
                path.to_string(),
                get("x-boss-user"),
                get(boss_core::machine_token::HEADER),
            ));
        };
        let (s1, s2, s3) = (seen.clone(), seen.clone(), seen.clone());
        let app = Router::new()
            .route(
                "/api/sensors",
                get(move |h: HeaderMap| async move {
                    record(&s1, "/api/sensors", &h);
                    if refuse {
                        return (StatusCode::SERVICE_UNAVAILABLE, "down").into_response();
                    }
                    AxJson(json!({"data": [
                        {"id": "stripe-balance", "source": "stripe-balance", "credential": "c",
                         "every_minutes": 15, "opens_kind": "", "subject_kind": "", "enabled": true,
                         "tenant_id": "t", "published_at": "2026-11-18T00:00:00Z",
                         "last_polled_at": "2026-11-18T02:15:00Z", "cursor_at": "2026-11-18T02:15:01Z"},
                        {"id": "stripe-sponsorships", "source": "stripe", "credential": "c",
                         "every_minutes": 15, "opens_kind": "k", "subject_kind": "custom",
                         "enabled": true, "tenant_id": "t", "published_at": "2026-11-18T00:00:00Z",
                         "last_polled_at": null, "cursor_at": null}
                    ], "total": 2}))
                    .into_response()
                }),
            )
            .route(
                "/api/sensors/stripe-balance/readings/latest",
                get(move |h: HeaderMap| {
                    let latest = latest.clone();
                    async move {
                        record(&s2, "latest:stripe-balance", &h);
                        AxJson(json!({"data": latest})).into_response()
                    }
                }),
            )
            .route(
                "/api/sensors/stripe-sponsorships/readings/latest",
                get(move |h: HeaderMap| async move {
                    record(&s3, "latest:stripe-sponsorships", &h);
                    (StatusCode::IM_A_TEAPOT, "charges are no account").into_response()
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), seen)
    }

    fn port(base: &str) -> SensorFinancialAccounts {
        SensorFinancialAccounts::with_client(
            base,
            boss_core::machine_token::Client::build_with_source(
                reqwest::Client::builder(),
                Arc::new(boss_core::machine_token::Source::fixed(Some(
                    "estate-token".into(),
                ))),
            )
            .unwrap(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn the_balance_sensor_is_read_through_the_sensor_door_and_projected() {
        let reading = json!({
            "sensor_id": "stripe-balance", "external_id": "balance@2026-11-18T02:15:01Z",
            "observed_at": "2026-11-18T02:15:01Z", "packet_id": null,
            "payload": {"available": [{"currency": "usd", "amount_cents": 98_765}],
                        "pending": [{"currency": "usd", "amount_cents": 1_234}], "livemode": true}
        });
        let (base, seen) = stub_jobs(reading, false).await;
        let got = port(&base)
            .accounts(at("2026-11-18T02:20:00Z"))
            .await
            .unwrap();
        assert_eq!(
            got.len(),
            1,
            "only the balance sensor is an account: {got:?}"
        );
        let a = &got[0];
        assert_eq!(
            (a.id.as_str(), a.provider.as_str()),
            ("stripe-balance", "stripe")
        );
        assert_eq!(a.balances[0].currency, "usd");
        assert_eq!(a.balances[0].available_cents, 98_765);
        assert_eq!(a.balances[0].pending_cents, 1_234);
        assert_eq!(a.observed_at, Some(at("2026-11-18T02:15:01Z")));
        assert!(!a.stale && a.unreadable.is_none(), "{a:?}");

        let seen = seen.lock().unwrap().clone();
        assert_eq!(
            seen.iter().map(|(p, _, _)| p.as_str()).collect::<Vec<_>>(),
            ["/api/sensors", "latest:stripe-balance"],
            "the charges sensor's readings are never asked for"
        );
        for (_, user, token) in &seen {
            let u: boss_policy_client::User = serde_json::from_str(user).unwrap();
            assert_eq!(u.id, "automation:ledger");
            assert_eq!(token, "estate-token");
        }
    }

    #[tokio::test]
    async fn no_reading_yet_is_an_account_with_no_balances_and_a_refusal_is_an_error() {
        let (base, _) = stub_jobs(Json::Null, false).await;
        let got = port(&base)
            .accounts(at("2026-11-18T02:20:00Z"))
            .await
            .unwrap();
        assert!(got[0].balances.is_empty() && got[0].stale, "{got:?}");
        assert!(got[0].unreadable.is_some(), "polled, read nothing: {got:?}");

        let (base, _) = stub_jobs(Json::Null, true).await;
        match port(&base).accounts(at("2026-11-18T02:20:00Z")).await {
            Err(FinancialAccountsError::Unreachable(why)) => assert!(why.contains("503"), "{why}"),
            other => panic!("an outage must not read as no accounts: {other:?}"),
        }
    }
}
