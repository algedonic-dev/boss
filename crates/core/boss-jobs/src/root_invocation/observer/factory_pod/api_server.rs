//! The observer's API-server pod reader: the cycle's [`FactoryPods`] over the
//! Kubernetes API, presenting the observer pod's own ServiceAccount token
//! (designs 89530c55, a9365399 and b1a57de0; backlog 7bfa8db1, next_action
//! step 1).
//!
//! WHY. The read-and-file cycle ([`super::cycle::FactoryPodObserver`], car
//! fce7287e) reads a pod through a port, and only test doubles implemented
//! it, so nothing a cluster said could reach the judgement. This is the
//! production side of that port, and nothing else.
//!
//! WHAT IT ASKS. One `GET /api/v1/namespaces/<namespace>/pods/<name>` per
//! read, with no query. Without a `resourceVersion` the API server answers
//! from storage by a quorum read, never from its watch cache, which is the
//! port's contract: the cycle dates a reading from the moment it asked. The
//! name is checked to be a Kubernetes object name before anything is sent,
//! so a caller's string cannot become another path.
//!
//! WHO IT IS. The bearer is the observer pod's OWN ServiceAccount token,
//! read from the kubelet's file on every read, because a bound token is
//! rotated in place and one read at boot would lapse. It is never the estate
//! machine token, which every agent door holds, the executor's own among
//! them (89530c55). The connection trusts only the cluster CA: the
//! platform's roots are off, plain HTTP and redirects are refused, proxies
//! are bypassed, and the bearer is written only after a handshake that CA
//! verified, the posture of `credentials::broker_stage::ClusterKeySet`.
//!
//! WHAT IT ANSWERS. `Some(pod)` only for a `200` whose body is a v1 Pod
//! named the name asked for, in the namespace asked of. `None` only for a
//! `404` whose body is the API server's own v1 Status saying THAT pod was
//! not found: a 404 from anything else in front of it (a proxy, a wrong
//! path) is not the API server saying the pod is gone. Everything else is an
//! error naming the URL and the status, and at most the Status `reason`
//! word; a body is never quoted. A body is read only up to
//! [`MAX_POD_BYTES`]. The cycle turns every error into `NoEvidence`, so a
//! read this module cannot vouch for files nothing.
//!
//! NO VALUE LEAVES THIS MODULE. The token is read per request into a
//! sensitive header; it is in no error, log line or Debug output.
//!
//! WHAT IT DOES NOT DO, as of 2026-12-16. Only the observer's program
//! (`super::cycle::program`) builds it, in the observer's own pod, whose
//! ServiceAccount may `get` pods in boss-dev and nothing else
//! (infra/cluster/manifests/boss-factory-observer.yaml, next_action step 3).
//! It does not choose the namespace (design b1a57de0 decision 3 keeps seats
//! in boss-dev; the caller passes it), nor which pods to read, nor the
//! deadline, which is the loop's beside the cycle's heartbeat. It lists and
//! watches nothing.

use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use reqwest::StatusCode;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderValue};
use serde_json::Value;

use super::cycle::FactoryPods;
use crate::credentials::broker_stage::{CLUSTER_CA_FILE, CLUSTER_TOKEN_FILE};

/// The most of one answer's body this reader takes. A bound, not a tunable:
/// etcd refuses a request over 1.5 MiB by default, so no stored pod is near
/// it, and its JSON rendering, managed fields included, stays well under
/// four. A larger answer is not a pod; it is refused before it is parsed.
pub const MAX_POD_BYTES: usize = 4 * 1024 * 1024;

/// The most of a mounted token or CA file this reader takes: the bound
/// `broker_stage` reads the same two files with.
const MAX_MOUNTED_FILE_BYTES: u64 = 64 * 1024;

/// The longest a Status `reason` may be and still be quoted. Its values are
/// one CamelCase word (`Forbidden`, `NotFound`); anything else is not quoted.
const MAX_REASON_CHARS: usize = 64;

/// Why a reader was not built. Never carries the token.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReaderUnbuilt {
    #[error(
        "the API server must be named by an https URL: the token crosses only a handshake the \
         cluster CA verified"
    )]
    NotHttps,
    #[error("the namespace is not a Kubernetes namespace name")]
    NotANamespace,
    #[error("a read needs a deadline: the timeout must be positive")]
    NoDeadline,
    #[error("the cluster CA could not be read: {0}")]
    ClusterCa(String),
    #[error("the HTTP client could not be built: {0}")]
    Client(String),
}

pub struct ApiServerPods {
    /// `<api server>/api/v1/namespaces/<namespace>/pods/`; a pod name
    /// completes it.
    pods: String,
    namespace: String,
    token_file: PathBuf,
    http: reqwest::Client,
}

impl std::fmt::Debug for ApiServerPods {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiServerPods")
            .field("pods", &self.pods)
            .field("token_file", &self.token_file)
            .finish()
    }
}

impl ApiServerPods {
    /// A reader in the observer's own pod: the kubelet's token and CA files.
    /// `api_server` is the cluster API's base URL; `namespace` is the seats'.
    pub fn in_pod(
        api_server: &str,
        namespace: &str,
        timeout: Duration,
    ) -> Result<Self, ReaderUnbuilt> {
        Self::new(
            api_server,
            namespace,
            Path::new(CLUSTER_CA_FILE),
            Path::new(CLUSTER_TOKEN_FILE),
            timeout,
        )
    }

    /// A reader trusting only the CA in `ca_file` and presenting the token
    /// in `token_file`, read afresh for every request. `timeout` bounds each
    /// read and is the caller's, so this module declares no deadline.
    pub fn new(
        api_server: &str,
        namespace: &str,
        ca_file: &Path,
        token_file: &Path,
        timeout: Duration,
    ) -> Result<Self, ReaderUnbuilt> {
        if !api_server.starts_with("https://") {
            return Err(ReaderUnbuilt::NotHttps);
        }
        check(namespace, timeout)?;
        let shown = ca_file.display();
        let ca = read_mounted(ca_file).map_err(ReaderUnbuilt::ClusterCa)?;
        if !ca.contains("-----BEGIN CERTIFICATE-----") {
            return Err(ReaderUnbuilt::ClusterCa(format!(
                "{shown}: holds no PEM certificate"
            )));
        }
        let ca = reqwest::Certificate::from_pem(ca.as_bytes()).map_err(|_| {
            ReaderUnbuilt::ClusterCa(format!("{shown}: not a readable certificate"))
        })?;
        let client = reqwest::Client::builder()
            .tls_built_in_root_certs(false)
            .add_root_certificate(ca)
            .https_only(true);
        Self::build(client, api_server, namespace, token_file, timeout)
    }

    /// The same reader over plain HTTP, for a loopback double only.
    #[cfg(test)]
    fn plain(
        base: &str,
        namespace: &str,
        token_file: &Path,
        timeout: Duration,
    ) -> Result<Self, ReaderUnbuilt> {
        check(namespace, timeout)?;
        Self::build(
            reqwest::Client::builder(),
            base,
            namespace,
            token_file,
            timeout,
        )
    }

    fn build(
        client: reqwest::ClientBuilder,
        base: &str,
        namespace: &str,
        token_file: &Path,
        timeout: Duration,
    ) -> Result<Self, ReaderUnbuilt> {
        let http = client
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(timeout)
            .build()
            .map_err(|e| ReaderUnbuilt::Client(e.to_string()))?;
        Ok(Self {
            pods: format!(
                "{}/api/v1/namespaces/{namespace}/pods/",
                base.trim_end_matches('/')
            ),
            namespace: namespace.to_owned(),
            token_file: token_file.to_owned(),
            http,
        })
    }

    /// The bearer header for one request, from the token file as it is now.
    /// An error names the path and the fault, never the content.
    fn bearer(&self) -> Result<HeaderValue, String> {
        let shown = self.token_file.display();
        let token = read_mounted(&self.token_file)?;
        let token = token.trim();
        if token.is_empty() {
            return Err(format!("{shown}: is empty"));
        }
        let mut bearer = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| format!("{shown}: not one header-safe line"))?;
        bearer.set_sensitive(true);
        Ok(bearer)
    }
}

#[async_trait]
impl FactoryPods for ApiServerPods {
    async fn read(&self, name: &str) -> Result<Option<Value>, String> {
        if !is_object_name(name) {
            return Err(
                "the name asked for is not a Kubernetes object name; nothing was asked".into(),
            );
        }
        let url = format!("{}{name}", self.pods);
        let bearer = self
            .bearer()
            .map_err(|why| format!("GET {url}: not asked, the pod token is unusable ({why})"))?;
        // reqwest's error names the URL and the fault, never a header.
        let resp = self
            .http
            .get(&url)
            .header(AUTHORIZATION, bearer)
            .header(ACCEPT, "application/json")
            .send()
            .await
            .map_err(|e| format!("GET {url}: the API server did not answer ({})", causes(&e)))?;
        let status = resp.status();
        let body = capped(resp, MAX_POD_BYTES)
            .await
            .map_err(|why| format!("GET {url}: answered {status}, and {why}"))?;
        judge(&url, &self.namespace, name, status, &body)
    }
}

/// What the API server's answer says about pod `namespace`/`name`. See the
/// module's WHAT IT ANSWERS.
fn judge(
    url: &str,
    namespace: &str,
    name: &str,
    status: StatusCode,
    body: &[u8],
) -> Result<Option<Value>, String> {
    let answer: Option<Value> = serde_json::from_slice(body).ok();
    match (status, answer) {
        (StatusCode::OK, Some(pod)) if is_the_pod(&pod, namespace, name) => Ok(Some(pod)),
        (StatusCode::OK, _) => Err(format!(
            "GET {url}: answered {status} with something other than pod {namespace}/{name}"
        )),
        (StatusCode::NOT_FOUND, Some(answer)) if says_no_such_pod(&answer, name) => Ok(None),
        (_, answer) => {
            let reason = answer
                .as_ref()
                .filter(|answer| is_status(answer))
                .and_then(|status| status["reason"].as_str())
                .filter(|reason| {
                    (1..=MAX_REASON_CHARS).contains(&reason.len())
                        && reason.chars().all(|c| c.is_ascii_alphabetic())
                })
                .map(|reason| format!(" ({reason})"))
                .unwrap_or_default();
            Err(format!(
                "GET {url}: answered {status}{reason}, which is neither pod {namespace}/{name} nor \
                 the API server saying it does not exist"
            ))
        }
    }
}

fn is_the_pod(pod: &Value, namespace: &str, name: &str) -> bool {
    pod["apiVersion"].as_str() == Some("v1")
        && pod["kind"].as_str() == Some("Pod")
        && pod["metadata"]["name"].as_str() == Some(name)
        && pod["metadata"]["namespace"].as_str() == Some(namespace)
}

fn is_status(answer: &Value) -> bool {
    answer["apiVersion"].as_str() == Some("v1") && answer["kind"].as_str() == Some("Status")
}

/// The API server's own answer that pod `name` does not exist.
fn says_no_such_pod(answer: &Value, name: &str) -> bool {
    is_status(answer)
        && answer["status"].as_str() == Some("Failure")
        && answer["reason"].as_str() == Some("NotFound")
        && answer["code"].as_u64() == Some(404)
        && answer["details"]["kind"].as_str() == Some("pods")
        && answer["details"]["name"].as_str() == Some(name)
}

/// A body read no further than `cap` bytes, whatever length it declares.
pub(super) async fn capped(mut resp: reqwest::Response, cap: usize) -> Result<Vec<u8>, String> {
    if let Some(declared) = resp.content_length().filter(|n| *n > cap as u64) {
        return Err(format!(
            "its body of {declared} bytes is larger than the {cap} taken here"
        ));
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("its body could not be read ({})", causes(&e)))?
    {
        if body.len() + chunk.len() > cap {
            return Err(format!(
                "its body is larger than the {cap} bytes taken here"
            ));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// An error and every cause under it: reqwest's outer words alone do not
/// tell a refused handshake from a timeout.
pub(super) fn causes(error: &reqwest::Error) -> String {
    use std::error::Error as _;
    let mut why = error.to_string();
    let mut cause = error.source();
    while let Some(inner) = cause {
        why.push_str(&format!("; caused by: {inner}"));
        cause = inner.source();
    }
    why
}

/// A bounded read of one mounted file. The error names the path and the
/// fault, never the content.
fn read_mounted(path: &Path) -> Result<String, String> {
    let shown = path.display();
    let meta = std::fs::metadata(path).map_err(|e| format!("{shown}: {e}"))?;
    if !meta.is_file() || meta.len() > MAX_MOUNTED_FILE_BYTES {
        return Err(format!("{shown}: not a regular file within bounds"));
    }
    std::fs::read_to_string(path).map_err(|e| format!("{shown}: {e}"))
}

fn check(namespace: &str, timeout: Duration) -> Result<(), ReaderUnbuilt> {
    if !is_namespace_name(namespace) {
        return Err(ReaderUnbuilt::NotANamespace);
    }
    if timeout.is_zero() {
        return Err(ReaderUnbuilt::NoDeadline);
    }
    Ok(())
}

/// Kubernetes' own limits, not this reader's: a namespace is a DNS-1123
/// label, a pod's name a DNS-1123 subdomain.
const DNS_LABEL_MAX_CHARS: usize = 63;
const DNS_SUBDOMAIN_MAX_CHARS: usize = 253;

/// Lowercase letters, digits, hyphens and (when `dots`) dots, beginning and
/// ending with a letter or digit: the shape both name rules below share.
fn dns_shaped(name: &str, longest: usize, dots: bool) -> bool {
    let inner = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    (1..=longest).contains(&name.len())
        && name.starts_with(inner)
        && name.ends_with(inner)
        && name
            .chars()
            .all(|c| inner(c) || c == '-' || (dots && c == '.'))
}

fn is_namespace_name(name: &str) -> bool {
    dns_shaped(name, DNS_LABEL_MAX_CHARS, false)
}

fn is_object_name(name: &str) -> bool {
    dns_shaped(name, DNS_SUBDOMAIN_MAX_CHARS, true)
}

#[cfg(test)]
mod tests;
