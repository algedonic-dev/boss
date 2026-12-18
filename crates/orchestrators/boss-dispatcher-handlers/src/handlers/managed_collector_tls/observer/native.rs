//! Fixed native GET mechanics, and the TLS Secret's one compare-and-swap.
//! Construction does not install authority.
use super::*;
use std::sync::Arc;

impl Target {
    fn path(&self) -> Result<String, Refused> {
        let named = |name: &str| {
            if installation::pod_name(name) {
                Ok(name.to_owned())
            } else {
                Err(Refused)
            }
        };
        Ok(match self {
            Target::Secret => format!("/api/v1/namespaces/{NAMESPACE}/secrets/{SECRET}"),
            Target::BrokerPod(name) => {
                format!("/api/v1/namespaces/{NAMESPACE}/pods/{}", named(name)?)
            }
            Target::PublicTrust => format!(
                "/api/v1/namespaces/boss-dev/configmaps/{}",
                installation::trust_name()?
            ),
            Target::CollectorJob(name) => {
                format!("/apis/batch/v1/namespaces/boss-dev/jobs/{}", named(name)?)
            }
            Target::CollectorPod(name) => {
                format!("/api/v1/namespaces/boss-dev/pods/{}", named(name)?)
            }
        })
    }
}
impl installation::HttpPodReader {
    // The only production caller supplies the fixed cluster origin. The
    // private base seam lets owning tests use a token-free loopback server.
    pub(super) async fn read_at(&self, target: Target, base: &str) -> Result<NativeReply, Refused> {
        self.request_at(target, base, None).await
    }
    /// The TLS Secret's compare-and-swap (68e53553). Every precondition is
    /// refused before anything is sent: without the exact uid and version a
    /// merge patch is a blind write, not a swap. The API server reads a
    /// resourceVersion of "0" as no precondition at all, and a real GET
    /// never answers it, so it is refused like an empty one (review
    /// 0ca84c28 A4).
    pub(super) async fn write_at(
        &self,
        observed: &SecretData,
        entries: &[(String, String)],
        base: &str,
    ) -> Result<NativeReply, Refused> {
        if observed.version.is_empty()
            || observed.version == "0"
            || entries.is_empty()
            || uuid::Uuid::parse_str(&observed.uid)
                .map_err(|_| Refused)?
                .is_nil()
        {
            return Err(Refused);
        }
        let references = entries
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect::<Vec<_>>();
        let body = crate::handlers::credential_issuer::secret_merge_patch(
            &references,
            Some(&observed.version),
            Some(&observed.uid),
        );
        self.request_at(Target::Secret, base, Some(body)).await
    }
    async fn request_at(
        &self,
        target: Target,
        base: &str,
        body: Option<serde_json::Value>,
    ) -> Result<NativeReply, Refused> {
        // The Secret is the one object the managed cache ever writes.
        if body.is_some() && target != Target::Secret {
            return Err(Refused);
        }
        let path = target.path()?;
        let mut original = NativeReply {
            target,
            status: None,
            headers: Vec::new(),
            body: Vec::new(),
            error: None,
        };
        let request = match body {
            Some(body) => self
                .client
                .patch(format!("{base}{path}"))
                .header("Content-Type", "application/merge-patch+json")
                .json(&body),
            None => self.client.get(format!("{base}{path}")),
        };
        let response = request.bearer_auth(&self.token).send().await;
        let mut response = match response {
            Ok(response) => response,
            Err(error) => {
                original.error = Some(with_causes(&error));
                return Ok(original);
            }
        };
        original.status = Some(response.status().as_u16());
        original.headers = response
            .headers()
            .iter()
            .map(|(key, value)| (key.to_string(), value.as_bytes().to_vec()))
            .collect();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    let remaining = (NATIVE_BODY_LIMIT + 1).saturating_sub(original.body.len());
                    original
                        .body
                        .extend_from_slice(&chunk[..chunk.len().min(remaining)]);
                    if original.body.len() > NATIVE_BODY_LIMIT {
                        // Keep exactly the bound, which is what a reader of
                        // a retained reply accepts; the error says the rest
                        // is missing (review 0ca84c28 A1, 68e53553).
                        original.body.truncate(NATIVE_BODY_LIMIT);
                        original.error =
                            Some("native body exceeded its bound; original is incomplete".into());
                        return Ok(original);
                    }
                }
                Ok(None) => return Ok(original),
                Err(error) => {
                    original.error = Some(with_causes(&error));
                    return Ok(original);
                }
            }
        }
    }
}
/// An error and every cause beneath it, `: `-joined. reqwest's own text
/// stops at "error sending request", so a read that timed out recorded only
/// that it failed, and red train 1b2ef0e0 could not say which (backlog
/// edca7e41).
fn with_causes(error: &dyn std::error::Error) -> String {
    std::iter::successors(Some(error), |e| e.source())
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(": ")
}
#[async_trait]
impl NativeReads for installation::HttpPodReader {
    async fn read(&self, target: Target) -> Result<NativeReply, Refused> {
        self.read_at(target, "https://kubernetes.default.svc").await
    }
}
#[async_trait]
impl TlsNative for installation::HttpPodReader {
    async fn compare_exchange(
        &self,
        observed: &SecretData,
        entries: &[(String, String)],
    ) -> Result<NativeReply, Refused> {
        // The request carries private slot values; no subscriber sees it.
        use tracing::instrument::WithSubscriber;
        self.write_at(observed, entries, "https://kubernetes.default.svc")
            .with_subscriber(tracing::subscriber::NoSubscriber::default())
            .await
    }
}
pub struct HttpCurrentTrust {
    native: Arc<dyn NativeReads>,
}
impl HttpCurrentTrust {
    pub fn new(native: Arc<dyn NativeReads>) -> Self {
        Self { native }
    }
}
#[async_trait]
impl CurrentTrustReader for HttpCurrentTrust {
    async fn observe(&self, invocation: uuid::Uuid) -> Result<CurrentTrustObservation, Refused> {
        if invocation.is_nil() {
            return Err(Refused);
        }
        let native = self.native.read(Target::PublicTrust).await?;
        Ok(CurrentTrustObservation {
            invocation,
            observation: uuid::Uuid::new_v4(),
            observed_at: evidence::wall_time(),
            native,
        })
    }
}
