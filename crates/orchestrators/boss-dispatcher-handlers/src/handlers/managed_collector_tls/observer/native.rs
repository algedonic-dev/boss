//! Fixed native GET mechanics, and the TLS Secret's one compare-and-swap.
//! Construction does not install authority.
use super::*;
use std::sync::Arc;

impl Target {
    /// The collection a launch group's CREATE is POSTed to. Only the two
    /// objects the CREATE journal owns have one (68e53553 S4).
    pub(crate) fn create_path(&self) -> Result<String, Refused> {
        match self {
            Self::ComputeJob(_) => Ok(format!(
                "/apis/batch/v1/namespaces/{}/jobs",
                crate::launch_job::NAMESPACE
            )),
            Self::Workspace(_) => Ok(format!(
                "/api/v1/namespaces/{}/persistentvolumeclaims",
                crate::launch_job::NAMESPACE
            )),
            _ => Err(Refused),
        }
    }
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
            Target::ComputeJob(name) | Target::Workspace(name) => {
                format!("{}/{}", self.create_path()?, named(name)?)
            }
            Target::ComputePods(job) => {
                // Spelled as the cluster spells a uid, so nothing a caller
                // adds reaches the query.
                let uid = uuid::Uuid::parse_str(job).map_err(|_| Refused)?;
                if uid.is_nil() || uid.to_string() != *job {
                    return Err(Refused);
                }
                crate::launch_job::pods_path(job)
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
    /// 0ca84c28 A4). The server parses the version as a number, so "00"
    /// and "000" are zero too (review ce0c9155 B2). Each entry names one of
    /// the lifecycle's own keys, once: its reader refuses a Secret holding
    /// any other, and a key sent twice reached the patch as whichever came
    /// last (review 0ca84c28 A5).
    pub(super) async fn write_at(
        &self,
        observed: &SecretData,
        entries: &[(String, String)],
        base: &str,
    ) -> Result<NativeReply, Refused> {
        swap_preconditions(observed, entries)?;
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
    /// [`TlsNative::fence`]: conditional on the exact uid and version, as
    /// the swap is, and it carries no slot.
    pub(super) async fn fence_at(
        &self,
        observed: &SecretData,
        mark: uuid::Uuid,
        base: &str,
    ) -> Result<NativeReply, Refused> {
        conditional(observed)?;
        if mark.is_nil() {
            return Err(Refused);
        }
        let body = serde_json::json!({"metadata": {
            "uid": observed.uid,
            "resourceVersion": observed.version,
            "annotations": {"boss.algedonic.dev/swap-fence": mark},
        }});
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
        let request = match body {
            Some(body) => self
                .client
                .patch(format!("{base}{path}"))
                .header("Content-Type", "application/merge-patch+json")
                .json(&body),
            None => self.client.get(format!("{base}{path}")),
        };
        let response = request.bearer_auth(&self.token).send().await;
        Ok(Self::capture_reply(target, response).await)
    }
    /// The whole reply as the cluster sent it, within its bounds. Shared by
    /// every native call, so the CREATE journal's POST keeps a reply exactly
    /// as a GET or the Secret's swap does (68e53553 S4).
    pub(crate) async fn capture_reply(
        target: Target,
        response: Result<reqwest::Response, reqwest::Error>,
    ) -> NativeReply {
        let mut original = NativeReply {
            target,
            status: None,
            headers: Vec::new(),
            body: Vec::new(),
            error: None,
        };
        let mut response = match response {
            Ok(response) => response,
            Err(error) => {
                original.error = Some(with_causes(&error));
                return original;
            }
        };
        original.status = Some(response.status().as_u16());
        // Whole headers, in order, up to their bound (review ce0c9155 B1,
        // 68e53553). `kept` starts at the list's opening bracket and each
        // header adds its JSON and the comma or bracket after it, so it is
        // exactly the length the retained record holds the list in, the
        // length its reader measures. Past the bound the reply is kept as
        // it stands, with its error; it is never an Err, since a swap that
        // was answered may have landed.
        let mut kept = 1_usize;
        for (name, value) in response.headers() {
            let header = (name.to_string(), value.as_bytes().to_vec());
            kept = kept.saturating_add(
                serde_json::to_vec(&header).map_or(usize::MAX, |json| json.len() + 1),
            );
            if kept > NATIVE_HEADERS_LIMIT {
                original.error =
                    Some("native headers exceeded their bound; original is incomplete".into());
                return original;
            }
            original.headers.push(header);
        }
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
                        return original;
                    }
                }
                Ok(None) => return original,
                Err(error) => {
                    original.error = Some(with_causes(&error));
                    return original;
                }
            }
        }
    }
}
/// What a swap must carry before anything is sent, read by the adapter that
/// sends it and by the journal that keeps its intent first (68e53553 S4): an
/// intent the adapter then refused unsent would stand UNKNOWN for good, and
/// two copies of this test could drift into one the other no longer makes.
pub(crate) fn swap_preconditions(
    observed: &SecretData,
    entries: &[(String, String)],
) -> Result<(), Refused> {
    let mut named = std::collections::BTreeSet::new();
    if entries.is_empty()
        || !entries
            .iter()
            .all(|(key, _)| SECRET_KEYS.contains(&key.as_str()) && named.insert(key.as_str()))
    {
        return Err(Refused);
    }
    conditional(observed)
}
/// An exact uid and a version the server reads as a precondition.
fn conditional(observed: &SecretData) -> Result<(), Refused> {
    if observed.version.trim_start_matches('0').is_empty()
        || uuid::Uuid::parse_str(&observed.uid)
            .map_err(|_| Refused)?
            .is_nil()
    {
        return Err(Refused);
    }
    Ok(())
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
    async fn fence(&self, observed: &SecretData, mark: uuid::Uuid) -> Result<NativeReply, Refused> {
        self.fence_at(observed, mark, "https://kubernetes.default.svc")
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
