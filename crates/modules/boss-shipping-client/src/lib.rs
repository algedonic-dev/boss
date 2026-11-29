//! HTTP client port for reaching the `boss-shipping` service.
//!
//! Currently exposes one question: "what's the current state of
//! outbound shipments?" for the warehouse-status projection
//! (operations-needs session 3, E1). The shape matches the wire
//! response from `/api/shipping/shipments/status-summary`.

use async_trait::async_trait;
use boss_core::http_client::{self, HttpClientError, ServiceLabel};
use boss_policy_client::User;
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

/// Service-name marker for the shared [`HttpClientError`]. Keeps the
/// `Display` text reading `"shipping service unreachable: …"`.
#[derive(Debug)]
pub struct Shipping;
impl ServiceLabel for Shipping {
    const NAME: &'static str = "shipping";
}

/// Transport error for the Shipping client. Alias of the shared
/// [`HttpClientError`] so existing constructors and matches keep
/// compiling.
pub type ShippingClientError = HttpClientError<Shipping>;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OutboundShipmentSummary {
    pub label_created: i64,
    pub picked_up: i64,
    pub in_transit: i64,
    pub exception: i64,
    /// Shipments delivered within the last 7 days — context for the
    /// "what went out this week" view.
    pub delivered_7d: i64,
    pub recent: Vec<OutboundShipmentRow>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutboundShipmentRow {
    pub id: String,
    pub status: String,
    pub carrier: String,
    pub destination: String,
    pub account_id: Option<String>,
    pub shipped_on: Option<NaiveDate>,
    pub estimated_delivery: Option<NaiveDate>,
    pub asset_id_count: usize,
}

#[async_trait]
pub trait ShippingClient: Send + Sync {
    /// Aggregate status view of outbound shipments currently in flight
    /// plus a small top-N of recent-delivery context.
    ///
    /// `caller` is the authenticated User of the request this read
    /// serves, forwarded unchanged: boss-shipping asks policy for it
    /// (backlog cda177ef). A refusal is an error, never an empty summary.
    async fn outbound_shipment_summary(
        &self,
        caller: &User,
    ) -> Result<OutboundShipmentSummary, ShippingClientError>;
}

pub struct ReqwestShippingClient {
    base_url: String,
    http: boss_core::machine_token::Client,
}

impl ReqwestShippingClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        let (base_url, http) = http_client::base(base_url);
        Self { base_url, http }
    }
}

#[async_trait]
impl ShippingClient for ReqwestShippingClient {
    async fn outbound_shipment_summary(
        &self,
        caller: &User,
    ) -> Result<OutboundShipmentSummary, ShippingClientError> {
        let url = format!(
            "{}/api/shipping/shipments/status-summary?direction=outbound",
            self.base_url
        );
        // The receiving CurrentUser extractor reads exactly this JSON. The
        // machine token says which service called, not who may read, so a
        // caller is never substituted here (the assets client's shape).
        let caller = serde_json::to_string(caller)
            .map_err(|e| ShippingClientError::MalformedBody(e.to_string()))?;
        let response = self
            .http
            .get(url)
            .header("x-boss-user", caller)
            .send()
            .await
            .map_err(|e| ShippingClientError::Unreachable(e.to_string()))?;
        if !response.status().is_success() {
            return Err(ShippingClientError::UnexpectedStatus(
                response.status().as_u16(),
            ));
        }
        response
            .json()
            .await
            .map_err(|e| ShippingClientError::MalformedBody(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Answers one request with `response` and returns the head it read.
    async fn asked(
        response: &'static str,
    ) -> (
        Result<OutboundShipmentSummary, ShippingClientError>,
        User,
        String,
    ) {
        let caller = User {
            id: "emp-reader".into(),
            role: "shipment-reader".into(),
            access_tier: boss_policy_client::AccessTier::User,
            territory_account_ids: vec![],
            direct_report_ids: vec!["emp-report".into()],
            department: Some("warehouse".into()),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client =
            ReqwestShippingClient::new(format!("http://{}", listener.local_addr().unwrap()));
        let served = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                let mut buf = [0; 4096];
                let n = socket.read(&mut buf).await.unwrap();
                assert_ne!(n, 0);
                head.extend_from_slice(&buf[..n]);
            }
            socket.write_all(response.as_bytes()).await.unwrap();
            String::from_utf8(head).unwrap()
        });
        let answer = client.outbound_shipment_summary(&caller).await;
        (answer, caller, served.await.unwrap())
    }

    /// boss-shipping asks policy about the caller (backlog cda177ef), so
    /// the request it judges carries the caller this was given, whole.
    #[tokio::test]
    async fn the_summary_request_carries_the_caller_it_was_given() {
        let (_, caller, head) = asked(
            "HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
        )
        .await;
        let sent = head
            .lines()
            .find_map(|line| line.strip_prefix("x-boss-user: "))
            .unwrap_or_else(|| panic!("the request named no caller: {head}"));
        assert_eq!(serde_json::from_str::<User>(sent).unwrap(), caller);
    }

    /// A refusal is not a warehouse with nothing in flight.
    #[tokio::test]
    async fn a_refused_summary_is_an_error_never_an_empty_one() {
        let (answer, _, _) =
            asked("HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").await;
        assert!(
            matches!(answer, Err(ShippingClientError::UnexpectedStatus(403))),
            "{answer:?}"
        );
    }
}
