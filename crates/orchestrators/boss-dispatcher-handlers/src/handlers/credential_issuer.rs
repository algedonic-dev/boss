//! The credential broker's ports + external adapters (7ee101aa).
//!
//! Split from `credential_rotate_forgejo.rs` deliberately: every call
//! in THIS file is aimed at a non-BOSS endpoint — the forge's admin
//! API (authenticated by the broker's root token), the Cloudflare v4
//! API (the broker's Cloudflare root token, packet 04e5f833), the
//! public edge, and the cluster's own API server (authenticated by
//! the pod's ServiceAccount bearer) — so there is no BOSS actor or
//! sim-origin to stamp, and the file sits on
//! `dispatcher-actor-stamp.sh`'s allow-list for the same recorded
//! reason as `webhook_notify.rs`. The handlers' calls to the jobs API
//! live in the handler files and ARE stamped.
//!
//! NO VALUE IN ANY ERROR: every adapter returns plain-string errors
//! built from URLs and statuses. Forgejo response bodies are dropped
//! on failure because they are not guaranteed value-free; Cloudflare
//! and k8s error bodies are kept (a v4 error envelope and a k8s
//! `Status` carry codes and messages, never a secret) because a
//! failure that cannot be read costs the next diagnosis its evidence
//! (CLAUDE.md §Diagnosis, 2026-09-09).

#[path = "credential_installation_read.rs"]
pub mod installation_read;

use async_trait::async_trait;
use base64::Engine as _;
use serde_json::{Value as JsonValue, json};
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Issuer port — the Forgejo token API behind a trait
// ---------------------------------------------------------------------------

/// One token as the issuer lists it. `token_last_eight` is the
/// identifier Forgejo exposes for cross-checking an installed value
/// against the ledger without ever holding the value itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenInfo {
    pub id: i64,
    pub name: String,
    pub token_last_eight: String,
}

/// The one moment the secret value exists outside its consumption
/// point: the mint response. It goes into the SecretStore and
/// nowhere else — not logs, not events, not errors.
#[derive(Debug, Clone)]
pub struct MintedToken {
    pub id: i64,
    pub sha1: String,
}

/// The Forgejo token API, verified against the live forge
/// (16.0.2+gitea-1.22.0 at the time of writing):
///   GET    /api/v1/admin/users/{u}/tokens?page=&limit=  — list, paged
///   POST   /api/v1/admin/users/{u}/tokens               — mint (201 → {id, sha1})
///   DELETE /api/v1/admin/users/{u}/tokens/{id}          — revoke
/// All three accept admin token auth (`Authorization: token …`),
/// unlike the non-admin `/users/{u}/tokens` route, which wants
/// BasicAuth. Errors are plain strings so fakes stay trivial.
#[async_trait]
pub trait ForgeTokenIssuer: Send + Sync {
    /// The user's WHOLE ledger, or an error — never a page of it. Every
    /// judgement the broker makes (which token a last eight names, whether
    /// a named token is already gone, whether a DELETE took) reads absence
    /// off this list, so a truncated one reads a live token as revoked
    /// (round-3 review of car 85b7b55f, F1c).
    async fn list_tokens(&self, user: &str) -> Result<Vec<TokenInfo>, String>;
    async fn create_token(
        &self,
        user: &str,
        name: &str,
        scopes: &[String],
    ) -> Result<MintedToken, String>;
    /// Delete by the NUMERIC id a ledger row carries — never by a name or
    /// any other string. The forge's route takes either, and a string
    /// reaches the URL path: `../../../../repos/david/boss` there is
    /// resolved by the client to `/api/v1/repos/david/boss` and sent with
    /// the broker's admin root token (round-3 review of car 85b7b55f,
    /// F1d). An `i64` has no spelling but digits and a sign, and the only
    /// ids the broker holds are the ones the ledger listed. `Ok(false)` =
    /// already absent, which a re-run treats as success (the point of
    /// revoking is absence).
    async fn delete_token(&self, user: &str, token_id: i64) -> Result<bool, String>;
    /// Verify by effect: authenticate a repo read with `token`.
    async fn repo_readable_with(&self, token: &str, repo: &str) -> Result<bool, String>;
    /// Verify by effect for a REGISTRY PUSH token (backlog 683d7fe9,
    /// design c8502e17): the forge's container registry accepts the first
    /// act of a push to `image` (`owner/name`) from `user` with `token` —
    /// an upload session opened, then cancelled, so nothing is stored. A
    /// token that only reads packages opens no session, which is why this
    /// is the proof and a bare login is not. `Ok(false)` = the registry
    /// refused the credential (401/403); anything else is an `Err`. The
    /// default refuses, so an issuer with no registry cannot answer yes.
    async fn registry_push_accepted_with(
        &self,
        user: &str,
        token: &str,
        image: &str,
    ) -> Result<bool, String> {
        let _ = (user, token, image);
        Err("this issuer has no container registry to prove a push against".into())
    }
}

// ---------------------------------------------------------------------------
// Secret port — where consumers pick the value up
// ---------------------------------------------------------------------------

/// A named k8s Secret key. The broker only ever touches secrets it
/// is name-granted (RBAC `resourceNames`); `write_key` requires the
/// Secret to pre-exist because `create` cannot be name-scoped.
#[async_trait]
pub trait SecretStore: Send + Sync {
    /// Atomic keys on the same observed object, refusing replacement as
    /// well as version movement. No fallback to an unconditional write.
    async fn write_keys_if(
        &self,
        namespace: &str,
        name: &str,
        entries: &[(&str, &str)],
        observed: &SecretData,
    ) -> Result<WriteAt, String> {
        let _ = (namespace, name, entries, observed);
        Err("this Secret store has no object-identity conditional write".into())
    }
    async fn read_key(
        &self,
        namespace: &str,
        name: &str,
        key: &str,
    ) -> Result<Option<String>, String>;
    async fn write_key(
        &self,
        namespace: &str,
        name: &str,
        key: &str,
        value: &str,
    ) -> Result<(), String>;
    /// Several keys of ONE Secret as one write, where the store can make
    /// it one: the GitHub App handler installs a token beside its expiry
    /// and provenance, and a reader must never see the new token under
    /// the old expiry. The default writes key by key, in order — enough
    /// for a store with no multi-key write; the k8s adapter overrides it
    /// with a single merge-patch.
    async fn write_keys(
        &self,
        namespace: &str,
        name: &str,
        entries: &[(&str, &str)],
    ) -> Result<(), String> {
        for (key, value) in entries {
            self.write_key(namespace, name, key, value).await?;
        }
        Ok(())
    }
    /// Every key of ONE Secret as one read, with the version it was read
    /// at — `None` when the Secret does not exist. One read cannot tear:
    /// a slot and its `minted-for` come from the same version (review
    /// 70d449f9 of car 3, N5). A store that reads key by key has no such
    /// read, and says so.
    async fn read_secret(&self, namespace: &str, name: &str) -> Result<Option<SecretData>, String> {
        let _ = (namespace, name);
        Err("this Secret store reads one key at a time".into())
    }
    /// [`SecretStore::write_keys`] only if the Secret is still at
    /// `version` — [`WriteAt::Moved`] when another writer got there
    /// first, and nothing is written. The broker's mint uses it so two
    /// concurrent firings of one rotation cannot both stage a value
    /// (review 70d449f9, N2).
    async fn write_keys_at(
        &self,
        namespace: &str,
        name: &str,
        entries: &[(&str, &str)],
        version: &str,
    ) -> Result<WriteAt, String> {
        let _ = (namespace, name, entries, version);
        Err("this Secret store has no conditional write".into())
    }
}

/// One Secret, read whole: its version and its keys. `Debug` names the
/// keys and never a value.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SecretData {
    pub uid: String,
    pub version: String,
    pub data: std::collections::BTreeMap<String, String>,
}

impl std::fmt::Debug for SecretData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretData")
            .field("uid", &self.uid)
            .field("version", &self.version)
            .field("keys", &self.data.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// What a conditional write found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteAt {
    Written,
    /// The Secret moved past the version the write was conditioned on.
    Moved,
}

// ---------------------------------------------------------------------------
// Estate-host clients
// ---------------------------------------------------------------------------

/// The one way this module builds a client that carries a credential to
/// an ESTATE host — the forge's admin API, the cluster API: every proxy
/// off, the environment's and any the builder named (backlog 6162aff2,
/// review bad26eb2). reqwest honours `HTTP_PROXY`/`HTTPS_PROXY`/
/// `ALL_PROXY` by default, and the forge is reached over PLAIN HTTP, so a
/// proxy exported where the dispatcher ran would have read the broker's
/// forge admin ROOT token in cleartext. The cluster API is HTTPS, but its
/// CA is added to the system roots rather than replacing them, and no
/// egress proxy has a reason to stand between a pod and its own cluster.
///
/// Deliberately NOT used by the third-party adapters below: Cloudflare
/// and GitHub are public HTTPS APIs validated against the system roots,
/// where an egress proxy is a legitimate deployment shape and relays
/// only ciphertext through CONNECT.
fn estate_client(builder: reqwest::ClientBuilder) -> Result<reqwest::Client, String> {
    builder
        .no_proxy()
        .build()
        .map_err(|e| format!("http client: {e}"))
}

// ---------------------------------------------------------------------------
// Forgejo adapter
// ---------------------------------------------------------------------------

pub struct ForgejoAdmin {
    client: reqwest::Client,
    base: String,
    root_token: String,
}

impl ForgejoAdmin {
    /// `root_token` is the broker's root credential (k8s Secret
    /// `boss-credential-broker-root`, key `forgejo-token`), handed in
    /// by the binary from env. It is held to sign requests and is
    /// never logged, serialized, or included in an error. Its base is the
    /// estate forge over plain HTTP, so the client is an [`estate_client`].
    pub fn new(
        base: impl Into<String>,
        root_token: impl Into<String>,
    ) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            client: estate_client(reqwest::Client::builder())?,
            base: base.into(),
            root_token: root_token.into(),
        }))
    }

    fn auth(&self) -> String {
        format!("token {}", self.root_token)
    }

    /// `/api/v1/admin/users/{user}/tokens` — the one place the admin token
    /// routes are spelled, and the one place `user` is judged against the
    /// forge's grammar before it enters a path.
    fn tokens_url(&self, user: &str) -> Result<String, String> {
        Ok(format!(
            "{}/api/v1/admin/users/{}/tokens",
            self.base.trim_end_matches('/'),
            forge_username(user)?
        ))
    }
}

/// Tokens asked for per page. Forgejo clamps a `limit` above its
/// MAX_RESPONSE_ITEMS (50 by default, lower if configured) down to it, so
/// a page may come back SHORTER than this with more to follow: a short
/// page is never read as the end, only an empty one is.
const TOKEN_PAGE: usize = 50;

/// Pages read before a listing is refused as unbounded — ten thousand
/// tokens at the default page, far past any user this estate holds.
const TOKEN_PAGES_MAX: usize = 200;

/// The forge's own username grammar, applied before `user` becomes part of
/// an admin URL path signed with the broker's root token (backlog
/// cd2745b2, round-4 review of car c4cbc6b5, A4). `forge_user` is rule-arg
/// data, and percent-encoding it is no defence — `%2e%2e` normalises back
/// to `..` — so a name the forge could never hold never reaches a URL.
///
/// Forgejo's rule (`modules/validation`, `IsValidUsername`, as in Gitea
/// 1.22 on which the estate's forge 16.0.2 is built): an ASCII letter or
/// digit, then letters, digits, `-`, `.` and `_`; no two of `-._` in a
/// row, none last; at most 40 characters (the user form's `MaxSize(40)`).
/// Every `user` the adapter below puts in a path passes through here.
pub fn forge_username(user: &str) -> Result<&str, String> {
    const MAX: usize = 40;
    let special = |c: char| matches!(c, '-' | '.' | '_');
    let mut chars = user.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_alphanumeric());
    let rest_ok = chars.all(|c| c.is_ascii_alphanumeric() || special(c));
    let runs_ok = !user
        .as_bytes()
        .windows(2)
        .any(|w| special(w[0] as char) && special(w[1] as char));
    let last_ok = !user.ends_with(special);
    if first_ok && rest_ok && runs_ok && last_ok && user.len() <= MAX {
        Ok(user)
    } else {
        Err(format!(
            "forge_user {user:?} is not a forge username (an ASCII letter or digit, then \
             letters, digits and -._ with none doubled or last, at most {MAX} characters); \
             it never enters an admin URL"
        ))
    }
}

/// A container image the registry proof may name: `owner/name`, exactly
/// two segments. `verify_image` is rule-arg data that enters a registry
/// URL path beside a freshly minted push token, so — as with
/// [`forge_username`], and for the reason round 3 of car 85b7b55f found
/// (F1d: a string in a path is a path) — an image the registry could
/// never hold never becomes a URL. The owner is held to the forge's
/// username grammar; the name to the OCI repository grammar's one-segment
/// form (lowercase letters and digits, single `.`, `_` or `-` between
/// them), at most 128 characters.
pub fn registry_image(image: &str) -> Result<&str, String> {
    const MAX: usize = 128;
    let refuse = || {
        format!(
            "verify_image {image:?} is not owner/name (a forge username, then a lowercase \
             image name of letters, digits and single ._- separators, at most {MAX} \
             characters); it never enters a registry URL"
        )
    };
    let (owner, name) = image.split_once('/').ok_or_else(refuse)?;
    forge_username(owner).map_err(|_| refuse())?;
    let sep = |c: char| matches!(c, '.' | '_' | '-');
    let word = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    let ends_ok = name.starts_with(word) && name.ends_with(word);
    let chars_ok = name.chars().all(|c| word(c) || sep(c));
    let runs_ok = !name
        .as_bytes()
        .windows(2)
        .any(|w| sep(w[0] as char) && sep(w[1] as char));
    if ends_ok && chars_ok && runs_ok && name.len() <= MAX {
        Ok(image)
    } else {
        Err(refuse())
    }
}

/// The upload session id the registry answers an opened push with, when
/// it is one this adapter will put back into a URL to cancel it: letters,
/// digits and `-` only (the forge mints a UUID), at most 64 characters.
fn upload_session(id: &str) -> Option<&str> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    ok.then_some(id)
}

/// One listed row, or `None` when the row lacks an id or a name.
fn token_row(r: &JsonValue) -> Option<TokenInfo> {
    Some(TokenInfo {
        id: r.get("id")?.as_i64()?,
        name: r.get("name")?.as_str()?.to_string(),
        token_last_eight: r
            .get("token_last_eight")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
    })
}

#[async_trait]
impl ForgeTokenIssuer for ForgejoAdmin {
    /// Read page after page until the forge answers an empty one (round-3
    /// review of car 85b7b55f, F1c: `?limit=50`, never paged, dropped the
    /// sixty-first token — the oldest, which a leaked one usually is — out
    /// of every judgement). Each way the result could be partial is
    /// refused rather than returned: a page repeating an id already read (a
    /// forge ignoring `page`), a row with no id or name, a total that
    /// disagrees with the forge's own `X-Total-Count`, a count that moves
    /// between pages, or more pages than any real ledger has.
    ///
    /// The count is held from page one and compared on EVERY page (round-4
    /// review of car c4cbc6b5, A2; backlog 796d8e64). Compared only at the
    /// empty page, a token revoked mid-listing went unseen: every later row
    /// shifts one place toward the front, the row crossing the page
    /// boundary is never read, and the rows read still add up to the
    /// forge's final count.
    async fn list_tokens(&self, user: &str) -> Result<Vec<TokenInfo>, String> {
        let base = self.tokens_url(user)?;
        let mut all: Vec<TokenInfo> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut first_total: Option<Option<usize>> = None;
        for page in 1..=TOKEN_PAGES_MAX {
            let url = format!("{base}?page={page}&limit={TOKEN_PAGE}");
            let resp = self
                .client
                .get(&url)
                .header("Authorization", self.auth())
                .send()
                .await
                .map_err(|e| format!("GET {url}: {e}"))?;
            let status = resp.status();
            if !status.is_success() {
                return Err(format!("GET {url} returned {status}"));
            }
            let total = resp
                .headers()
                .get("x-total-count")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<usize>().ok());
            let count = |t: Option<usize>| t.map_or("no count".to_string(), |t| t.to_string());
            match first_total {
                None => first_total = Some(total),
                Some(first) if first != total => {
                    return Err(format!(
                        "GET {base}: page 1 counted {} tokens and page {page} counts {}; \
                         refusing a ledger that moved while it was read",
                        count(first),
                        count(total)
                    ));
                }
                Some(_) => {}
            }
            let rows: Vec<JsonValue> = resp.json().await.map_err(|e| format!("{url}: {e}"))?;
            if rows.is_empty() {
                return match total {
                    Some(t) if t != all.len() => Err(format!(
                        "GET {base}: read {} tokens to an empty page, but the forge counts \
                         {t}; refusing a ledger that moved or was cut short while it was read",
                        all.len()
                    )),
                    _ => Ok(all),
                };
            }
            for r in &rows {
                let t = token_row(r).ok_or_else(|| {
                    format!("GET {url}: a listed token carries no id or name; refusing a ledger with a row it cannot read")
                })?;
                if !seen.insert(t.id) {
                    return Err(format!(
                        "GET {url}: page {page} repeats token id {}, already read on an earlier \
                         page — the forge is not paging this listing; refusing a ledger that may \
                         be partial",
                        t.id
                    ));
                }
                all.push(t);
            }
        }
        Err(format!(
            "GET {base}: still listing after {TOKEN_PAGES_MAX} pages of {TOKEN_PAGE}; refusing an \
             unbounded ledger"
        ))
    }

    async fn create_token(
        &self,
        user: &str,
        name: &str,
        scopes: &[String],
    ) -> Result<MintedToken, String> {
        let url = self.tokens_url(user)?;
        let resp = self
            .client
            .post(&url)
            .header("Authorization", self.auth())
            .json(&json!({ "name": name, "scopes": scopes }))
            .send()
            .await
            .map_err(|e| format!("POST {url}: {e}"))?;
        let status = resp.status();
        if !status.is_success() {
            // Body deliberately dropped: issuer error bodies are not
            // guaranteed value-free, and a status is enough to act on.
            return Err(format!("POST {url} returned {status}"));
        }
        let body: JsonValue = resp.json().await.map_err(|e| format!("{url}: {e}"))?;
        let id = body
            .get("id")
            .and_then(|v| v.as_i64())
            .ok_or_else(|| format!("POST {url}: response missing id"))?;
        let sha1 = body
            .get("sha1")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("POST {url}: response missing sha1"))?
            .to_string();
        Ok(MintedToken { id, sha1 })
    }

    async fn delete_token(&self, user: &str, token_id: i64) -> Result<bool, String> {
        let url = format!("{}/{token_id}", self.tokens_url(user)?);
        let resp = self
            .client
            .delete(&url)
            .header("Authorization", self.auth())
            .send()
            .await
            .map_err(|e| format!("DELETE {url}: {e}"))?;
        match resp.status() {
            s if s.is_success() => Ok(true),
            reqwest::StatusCode::NOT_FOUND => Ok(false),
            s => Err(format!("DELETE {url} returned {s}")),
        }
    }

    async fn repo_readable_with(&self, token: &str, repo: &str) -> Result<bool, String> {
        let url = format!("{}/api/v1/repos/{repo}", self.base.trim_end_matches('/'));
        let resp = self
            .client
            .get(&url)
            .header("Authorization", format!("token {token}"))
            .send()
            .await
            .map_err(|e| format!("GET {url}: {e}"))?;
        Ok(resp.status().is_success())
    }

    /// The OCI distribution push, first act only (Forgejo's container
    /// routes, as in Gitea 1.22 `routers/api/packages/container`):
    ///   POST   /v2/{owner}/{name}/blobs/uploads/         — 202, Docker-Upload-UUID
    ///   DELETE /v2/{owner}/{name}/blobs/uploads/{uuid}   — cancel the session
    /// Basic auth, the user and the token as its password — the pair
    /// `docker login` stores. The forge checks the token's package WRITE
    /// scope before it opens a session, so 202 is the registry accepting a
    /// push from this credential; no blob is sent, and the session is
    /// cancelled so nothing is left to clean (a cancel that fails leaves a
    /// session the forge's own package cleanup expires; it is not this
    /// proof's failure and is not reported as one). NOT measured against
    /// the live forge by the car that wrote it — the first rotation is the
    /// measurement, and a wrong reading here fails closed: `verified` is
    /// not recorded and nothing is revoked.
    async fn registry_push_accepted_with(
        &self,
        user: &str,
        token: &str,
        image: &str,
    ) -> Result<bool, String> {
        let user = forge_username(user)?;
        let image = registry_image(image)?;
        let url = format!(
            "{}/v2/{image}/blobs/uploads/",
            self.base.trim_end_matches('/')
        );
        let resp = self
            .client
            .post(&url)
            .basic_auth(user, Some(token))
            .header(reqwest::header::CONTENT_LENGTH, 0)
            .send()
            .await
            .map_err(|e| format!("POST {url}: {e}"))?;
        match resp.status() {
            reqwest::StatusCode::ACCEPTED => {
                let session = resp
                    .headers()
                    .get("docker-upload-uuid")
                    .and_then(|v| v.to_str().ok())
                    .and_then(upload_session)
                    .map(str::to_string);
                if let Some(session) = session {
                    let cancel = format!("{url}{session}");
                    let cancelled = self
                        .client
                        .delete(&cancel)
                        .basic_auth(user, Some(token))
                        .send()
                        .await
                        .map(|r| r.status().is_success())
                        .unwrap_or(false);
                    if !cancelled {
                        tracing::warn!(
                            image,
                            "the registry proof's upload session was not cancelled; the forge's \
                             package cleanup expires it"
                        );
                    }
                }
                Ok(true)
            }
            reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN => Ok(false),
            // Body dropped, as every Forgejo failure here is.
            s => Err(format!(
                "POST {url} returned {s}; neither a push accepted (202) nor a credential \
                 refused (401/403)"
            )),
        }
    }
}

// ---------------------------------------------------------------------------
// Kubernetes adapter — raw REST against the in-cluster API
// ---------------------------------------------------------------------------

pub struct KubeSecretStore {
    client: reqwest::Client,
    base: String,
    bearer: String,
}

impl KubeSecretStore {
    /// Build from an explicit endpoint + credential (tests, or an
    /// out-of-cluster operator context). `ca_pem` is the cluster CA;
    /// `None` means the endpoint's cert chains to a system root
    /// (plain-http test stubs also land here). The cluster API is an
    /// estate host, so the client is an [`estate_client`].
    pub fn new(
        base: impl Into<String>,
        bearer: impl Into<String>,
        ca_pem: Option<&[u8]>,
    ) -> Result<Arc<Self>, String> {
        let mut b = reqwest::Client::builder();
        if let Some(pem) = ca_pem {
            let cert =
                reqwest::Certificate::from_pem(pem).map_err(|e| format!("cluster CA: {e}"))?;
            b = b.add_root_certificate(cert);
        }
        Ok(Arc::new(Self {
            client: estate_client(b)?,
            base: base.into(),
            bearer: bearer.into(),
        }))
    }

    /// The standard in-cluster contract: KUBERNETES_SERVICE_HOST/PORT
    /// + the mounted ServiceAccount token and CA.
    pub fn in_cluster() -> Result<Arc<Self>, String> {
        const SA: &str = "/var/run/secrets/kubernetes.io/serviceaccount";
        let host = std::env::var("KUBERNETES_SERVICE_HOST")
            .map_err(|_| "KUBERNETES_SERVICE_HOST unset (not in a cluster)".to_string())?;
        let port = std::env::var("KUBERNETES_SERVICE_PORT").unwrap_or_else(|_| "443".into());
        let token = std::fs::read_to_string(format!("{SA}/token"))
            .map_err(|e| format!("read SA token: {e}"))?;
        let ca = std::fs::read(format!("{SA}/ca.crt")).map_err(|e| format!("read SA ca: {e}"))?;
        Self::new(
            format!("https://{host}:{port}"),
            token.trim().to_string(),
            Some(&ca),
        )
    }
}

#[async_trait]
impl SecretStore for KubeSecretStore {
    async fn read_key(
        &self,
        namespace: &str,
        name: &str,
        key: &str,
    ) -> Result<Option<String>, String> {
        let url = format!(
            "{}/api/v1/namespaces/{namespace}/secrets/{name}",
            self.base.trim_end_matches('/')
        );
        let resp = self
            .client
            .get(&url)
            .bearer_auth(&self.bearer)
            .send()
            .await
            .map_err(|e| format!("GET {url}: {e}"))?;
        match resp.status() {
            reqwest::StatusCode::NOT_FOUND => return Ok(None),
            s if !s.is_success() => return Err(format!("GET {url} returned {s}")),
            _ => {}
        }
        let body: JsonValue = resp.json().await.map_err(|e| format!("{url}: {e}"))?;
        let Some(b64) = body
            .get("data")
            .and_then(|d| d.get(key))
            .and_then(|v| v.as_str())
        else {
            return Ok(None);
        };
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| format!("secret {namespace}/{name} key {key}: base64: {e}"))?;
        String::from_utf8(bytes)
            .map(|s| Some(s.trim().to_string()))
            .map_err(|_| format!("secret {namespace}/{name} key {key}: not utf-8"))
    }

    async fn write_key(
        &self,
        namespace: &str,
        name: &str,
        key: &str,
        value: &str,
    ) -> Result<(), String> {
        self.write_keys(namespace, name, &[(key, value)]).await
    }

    /// One merge-patch carrying every key: the API server applies it
    /// whole or not at all.
    async fn write_keys(
        &self,
        namespace: &str,
        name: &str,
        entries: &[(&str, &str)],
    ) -> Result<(), String> {
        self.patch_data(namespace, name, entries, None, None)
            .await
            .and_then(|w| match w {
                WriteAt::Written => Ok(()),
                WriteAt::Moved => Err(format!(
                    "PATCH secret {namespace}/{name} answered 409 with no version asked for"
                )),
            })
    }

    /// One GET: the whole `data` map, base64-decoded, and the
    /// resourceVersion it was read at.
    async fn read_secret(&self, namespace: &str, name: &str) -> Result<Option<SecretData>, String> {
        let url = format!(
            "{}/api/v1/namespaces/{namespace}/secrets/{name}",
            self.base.trim_end_matches('/')
        );
        let resp = self
            .client
            .get(&url)
            .bearer_auth(&self.bearer)
            .send()
            .await
            .map_err(|e| format!("GET {url}: {e}"))?;
        match resp.status() {
            reqwest::StatusCode::NOT_FOUND => return Ok(None),
            s if !s.is_success() => return Err(format!("GET {url} returned {s}")),
            _ => {}
        }
        let body: JsonValue = resp.json().await.map_err(|e| format!("{url}: {e}"))?;
        let version = body
            .pointer("/metadata/resourceVersion")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| format!("secret {namespace}/{name}: no metadata.resourceVersion"))?
            .to_string();
        let mut data = std::collections::BTreeMap::new();
        for (key, v) in body
            .get("data")
            .and_then(JsonValue::as_object)
            .into_iter()
            .flatten()
        {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(v.as_str().unwrap_or_default())
                .map_err(|e| format!("secret {namespace}/{name} key {key}: base64: {e}"))?;
            let text = String::from_utf8(bytes)
                .map_err(|_| format!("secret {namespace}/{name} key {key}: not utf-8"))?;
            data.insert(key.clone(), text.trim().to_string());
        }
        let uid = body
            .pointer("/metadata/uid")
            .and_then(JsonValue::as_str)
            .filter(|uid| !uid.is_empty())
            .ok_or_else(|| format!("secret {namespace}/{name}: no metadata.uid"))?
            .to_string();
        Ok(Some(SecretData { uid, version, data }))
    }

    /// The merge-patch carries `metadata.resourceVersion`, which the API
    /// server treats as a precondition: 409 Conflict when the Secret has
    /// moved, and nothing applied.
    async fn write_keys_at(
        &self,
        namespace: &str,
        name: &str,
        entries: &[(&str, &str)],
        version: &str,
    ) -> Result<WriteAt, String> {
        self.patch_data(namespace, name, entries, Some(version), None)
            .await
    }

    async fn write_keys_if(
        &self,
        namespace: &str,
        name: &str,
        entries: &[(&str, &str)],
        observed: &SecretData,
    ) -> Result<WriteAt, String> {
        if observed.uid.is_empty() || observed.version.is_empty() {
            return Err("Secret precondition lacks UID or resourceVersion".into());
        }
        self.patch_data(
            namespace,
            name,
            entries,
            Some(&observed.version),
            Some(&observed.uid),
        )
        .await
    }
}

impl KubeSecretStore {
    async fn patch_data(
        &self,
        namespace: &str,
        name: &str,
        entries: &[(&str, &str)],
        version: Option<&str>,
        uid: Option<&str>,
    ) -> Result<WriteAt, String> {
        let url = format!(
            "{}/api/v1/namespaces/{namespace}/secrets/{name}",
            self.base.trim_end_matches('/')
        );
        let body = secret_merge_patch(entries, version, uid);
        let resp = self
            .client
            .patch(&url)
            .bearer_auth(&self.bearer)
            .header("Content-Type", "application/merge-patch+json")
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("PATCH {url}: {e}"))?;
        match resp.status() {
            s if s.is_success() => Ok(WriteAt::Written),
            reqwest::StatusCode::CONFLICT if version.is_some() => Ok(WriteAt::Moved),
            reqwest::StatusCode::NOT_FOUND => Err(format!(
                "secret {namespace}/{name} does not exist — the broker is \
                 deliberately not granted `create` (it cannot be name-scoped); \
                 the cluster converge creates it empty from this rule's \
                 secret_namespace / secret_name (cluster-deploy-lib.sh \
                 ensure_declared_secrets, packet field secrets_declared), so \
                 main has not converged since the rule declared it"
            )),
            s => Err(format!("PATCH {url} returned {s}")),
        }
    }
}

/// The one definition of a Secret data patch and its uid/resourceVersion
/// precondition. The broker's rotation sends it, and so does the managed
/// cache's TLS compare-and-swap, which must keep the exact body it sent
/// (68e53553): two copies of this shape could drift into a precondition one
/// of them no longer sends.
pub(super) fn secret_merge_patch(
    entries: &[(&str, &str)],
    version: Option<&str>,
    uid: Option<&str>,
) -> JsonValue {
    let data: serde_json::Map<String, JsonValue> = entries
        .iter()
        .map(|(k, v)| {
            (
                (*k).to_string(),
                JsonValue::String(base64::engine::general_purpose::STANDARD.encode(v)),
            )
        })
        .collect();
    match (version, uid) {
        (Some(v), Some(uid)) => {
            json!({ "metadata": { "resourceVersion": v, "uid": uid }, "data": data })
        }
        (Some(v), None) => json!({ "metadata": { "resourceVersion": v }, "data": data }),
        (None, _) => json!({ "data": data }),
    }
}

/// Registered when the binary lacks broker configuration, so a rule
/// naming the rotation handler dead-letters loudly with the missing
/// knob's name instead of tripping `UnknownHandler` and aborting
/// dispatch for every co-fired rule.
pub struct Unconfigured(pub String);

impl Unconfigured {
    /// The fallback for a broker client the dispatcher could not BUILD at
    /// boot — the forge admin client, the in-cluster k8s client — said as
    /// an ERROR the moment it is taken (backlog 3107bfb1, review a2172ed3
    /// of car 01872c8e). Until then the binary registered Unconfigured in
    /// silence and booted green, and the first anyone heard of a broker
    /// that could not rotate was a rotation dead-lettering on its packet.
    /// An unset root token is not this: that is a deployment without the
    /// broker, and it stays a quiet fallback.
    pub fn at_boot(why: String) -> Arc<Self> {
        tracing::error!(
            reason = %why,
            "credential broker client unavailable at boot: every rotation it serves will dead-letter"
        );
        Arc::new(Self(why))
    }

    /// Optional deployments have no broker roots. A missing cluster
    /// credential there is expected, not a broken configured broker
    /// (backlog b69c2be2). Keep the same refusal for a later invocation.
    pub fn at_boot_if_configured(why: String, configured: bool) -> Arc<Self> {
        if configured {
            Self::at_boot(why)
        } else {
            Arc::new(Self(why))
        }
    }
}

#[async_trait]
impl ForgeTokenIssuer for Unconfigured {
    async fn list_tokens(&self, _u: &str) -> Result<Vec<TokenInfo>, String> {
        Err(self.0.clone())
    }
    async fn create_token(&self, _u: &str, _n: &str, _s: &[String]) -> Result<MintedToken, String> {
        Err(self.0.clone())
    }
    async fn delete_token(&self, _u: &str, _t: i64) -> Result<bool, String> {
        Err(self.0.clone())
    }
    async fn repo_readable_with(&self, _t: &str, _r: &str) -> Result<bool, String> {
        Err(self.0.clone())
    }
    async fn registry_push_accepted_with(
        &self,
        _u: &str,
        _t: &str,
        _i: &str,
    ) -> Result<bool, String> {
        Err(self.0.clone())
    }
}

#[async_trait]
impl SecretStore for Unconfigured {
    async fn read_key(&self, _n: &str, _s: &str, _k: &str) -> Result<Option<String>, String> {
        Err(self.0.clone())
    }
    async fn write_key(&self, _n: &str, _s: &str, _k: &str, _v: &str) -> Result<(), String> {
        Err(self.0.clone())
    }
    async fn read_secret(&self, _n: &str, _s: &str) -> Result<Option<SecretData>, String> {
        Err(self.0.clone())
    }
    async fn write_keys_at(
        &self,
        _n: &str,
        _s: &str,
        _e: &[(&str, &str)],
        _v: &str,
    ) -> Result<WriteAt, String> {
        Err(self.0.clone())
    }
}

// ---------------------------------------------------------------------------
// Cloudflare Tunnel port — the second issuer (packet 04e5f833)
// ---------------------------------------------------------------------------

/// One tunnel as the account lists it. `connections` is the number of
/// live connector connections the API reports for it — the fact the
/// revoke phase refuses to delete under (a tunnel with a connector
/// still attached is serving somebody).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelInfo {
    pub id: String,
    pub name: String,
    pub connections: usize,
}

/// The account + zone the root token reaches. Both ids come from ONE
/// `GET /zones?name=<zone>` — the zone object carries its `account.id`,
/// and Zone:Read is in the root token's grant, so no second permission
/// (Account Settings:Read for `GET /accounts`) is needed to learn the
/// account tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZoneInfo {
    pub zone_id: String,
    pub account_id: String,
}

/// One DNS record as the zone lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsRecord {
    pub id: String,
    pub name: String,
    pub record_type: String,
    pub content: String,
    pub proxied: bool,
}

/// The Cloudflare v4 API surface the tunnel rotation needs, measured
/// from cloudflared's own client (`cfapi/tunnel.go`, master 2026-09-16)
/// and the zone/DNS calls `boss-tls.yaml` already makes:
/// ```text
///   GET    /zones?name=<zone>                                  — zone id + account id
///   GET    /accounts/{a}/cfd_tunnel?name=<n>&is_deleted=false  — ledger by name
///   GET    /accounts/{a}/cfd_tunnel?is_deleted=false            — the whole ledger
///   POST   /accounts/{a}/cfd_tunnel {name, tunnel_secret, config_src}
///   GET    /accounts/{a}/cfd_tunnel/{id}/connections           — [{id, conns: [...]}]
///   DELETE /accounts/{a}/cfd_tunnel/{id}                       — refuses under live conns
///   GET    /zones/{z}/dns_records?type=CNAME&name=<fqdn>
///   POST   /zones/{z}/dns_records / PATCH /zones/{z}/dns_records/{id}
/// ```
/// The tunnel secret is generated CLIENT-SIDE (32 random bytes,
/// base64) exactly as `cloudflared tunnel create` does, so the
/// credentials file can be built from what the handler already holds
/// and never depends on the create response echoing it back.
#[async_trait]
pub trait CloudflareTunnels: Send + Sync {
    async fn zone(&self, zone_name: &str) -> Result<ZoneInfo, String>;
    async fn find_tunnel(&self, account_id: &str, name: &str)
    -> Result<Option<TunnelInfo>, String>;
    /// Every live tunnel the account lists (`is_deleted=false`). The
    /// revoke phase DISCOVERS what to retire from this list (5e8efcf5)
    /// instead of needing the old tunnel named on the scope step.
    async fn list_tunnels(&self, account_id: &str) -> Result<Vec<TunnelInfo>, String>;
    /// `tunnel_secret_b64` is the base64 of >= 32 random bytes. Returns
    /// the new tunnel's id.
    async fn create_tunnel(
        &self,
        account_id: &str,
        name: &str,
        tunnel_secret_b64: &str,
    ) -> Result<String, String>;
    /// Live connections across every connector attached to the tunnel.
    async fn tunnel_connections(&self, account_id: &str, tunnel_id: &str) -> Result<usize, String>;
    /// `Ok(false)` = already absent. Deliberately NO `cascade=true`: a
    /// tunnel with live connections is refused by the API, and that
    /// refusal is the safety the revoke phase relies on.
    async fn delete_tunnel(&self, account_id: &str, tunnel_id: &str) -> Result<bool, String>;
    async fn find_dns_record(
        &self,
        zone_id: &str,
        record_type: &str,
        name: &str,
    ) -> Result<Option<DnsRecord>, String>;
    async fn create_dns_record(
        &self,
        zone_id: &str,
        record_type: &str,
        name: &str,
        content: &str,
        proxied: bool,
        comment: &str,
    ) -> Result<(), String>;
    async fn update_dns_record(
        &self,
        zone_id: &str,
        record_id: &str,
        content: &str,
        proxied: bool,
        comment: &str,
    ) -> Result<(), String>;
    /// Verify by effect through the edge: the HTTP status the public
    /// hostname answers at `path` (an `Err` is a transport failure,
    /// not a status).
    async fn edge_status(&self, hostname: &str, path: &str) -> Result<u16, String>;
}

/// Restart a Deployment so a connector that reads its credentials
/// file at start picks the new file up. `Ok(false)` = no such
/// Deployment (the connector car has not landed here yet) — recorded,
/// not fatal, because the install is still complete.
#[async_trait]
pub trait WorkloadRestarter: Send + Sync {
    /// Is the Deployment there at all? Asked BEFORE a rotation mints:
    /// pointing the public hostnames at a tunnel no connector serves
    /// is an outage, not a rotation.
    async fn deployment_exists(&self, namespace: &str, name: &str) -> Result<bool, String>;
    /// `reason` is what the rollout is FOR (the rotation packet + the
    /// new tunnel id): it becomes the pod-template annotation whose
    /// change triggers the rollout, so the same rotation asked twice
    /// is one restart, and the reason is readable on the pod.
    async fn restart_deployment(
        &self,
        namespace: &str,
        name: &str,
        reason: &str,
    ) -> Result<bool, String>;
}

/// One record as the declaration resolves it: what the zone should
/// hold at (name, type). The shape `dns.observe` writes when it applies
/// an interlocked record (198c5fe9) — content already resolved (a
/// `tunnel:` reference becomes `<uuid>.cfargotunnel.com` before this is
/// built), `comment` naming the declaration and the packet that applied
/// it so the dashboard says where the record came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZoneRecordSpec {
    pub name: String,
    pub record_type: String,
    pub content: String,
    pub proxied: bool,
    pub ttl: u32,
    pub comment: String,
}

/// The zone as a whole — every record `GET /zones/{z}/dns_records`
/// lists, returned RAW (the v4 `result` rows) so the comparator in the
/// tree (`infra/cluster/dns/check-declared.sh`) reads exactly what the
/// API said and the Rust side holds no second definition of a record.
/// The `dns.observe` handler's read (backlog 5e58922c); Zone:Read plus
/// Zone:DNS:Edit are in the broker's root grant, and the root token is
/// the ONLY credential that can see the zone, which is why the read
/// lives behind this port and not in a script somewhere.
///
/// The three writes are the apply half (198c5fe9): the handler holds
/// the whole zone from `zone_records`, so it knows every record id and
/// never needs a find — it deletes what conflicts with a declared CNAME
/// at the same name, creates the declared record, or corrects a
/// drifted one in place. `zone_info` is the same `GET /zones?name=`
/// the rotation makes: the account id is where the zone's Access
/// applications live.
#[async_trait]
pub trait ZoneRecords: Send + Sync {
    async fn zone_records(&self, zone_name: &str) -> Result<Vec<JsonValue>, String>;
    async fn zone_info(&self, zone_name: &str) -> Result<ZoneInfo, String>;
    async fn create_record(&self, zone_id: &str, spec: &ZoneRecordSpec) -> Result<(), String>;
    async fn update_record(
        &self,
        zone_id: &str,
        record_id: &str,
        spec: &ZoneRecordSpec,
    ) -> Result<(), String>;
    async fn delete_record(&self, zone_id: &str, record_id: &str) -> Result<(), String>;
}

/// One policy attached to an Access application, as the account lists
/// it: `include` is the raw rule list (`[{"email": {"email": ...}}]`
/// and kin) so a rule kind the declaration has no vocabulary for is
/// still printed on a DRIFT verdict, never dropped. `precedence` is
/// read back because a create has to avoid every one the account
/// already holds (see [`AccessPolicySpec::precedence`]); 0 when the
/// listing carries none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessPolicy {
    pub id: String,
    pub name: String,
    pub decision: String,
    pub include: Vec<JsonValue>,
    pub precedence: u32,
}

/// One Cloudflare Access application as the account lists it, with
/// the policies attached to it. `domain` is the hostname it fronts —
/// the identity the declaration matches on (`name` is whatever the
/// dashboard called it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessApp {
    pub id: String,
    pub name: String,
    pub domain: String,
    pub app_type: String,
    pub session_duration: String,
    pub policies: Vec<AccessPolicy>,
}

/// What a declared application is created as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessAppSpec {
    pub name: String,
    pub domain: String,
    pub app_type: String,
    pub session_duration: String,
}

impl AccessAppSpec {
    /// The request that creates it. A signed plan prints this value, so
    /// what David read is what is sent.
    pub fn body(&self) -> JsonValue {
        json!({
            "name": self.name,
            "domain": self.domain,
            "type": self.app_type,
            "session_duration": self.session_duration,
        })
    }
}

/// What a declared policy is created as, on one application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessPolicySpec {
    pub name: String,
    pub decision: String,
    pub include: Vec<JsonValue>,
    /// Cloudflare's documented rule is "unique within an app"; the
    /// rule it ENFORCES is wider. Measured 2026-09-16 15:06Z (packet
    /// ca4dd287): the first policy on a freshly created application,
    /// sent with precedence 1, was refused `12130 policy precedences
    /// must be unique` eight deliveries running — the only policy at
    /// 1 anywhere was the dashboard's, on another application. So a
    /// caller chooses one above every precedence the ACCOUNT lists,
    /// which satisfies either reading of the rule.
    pub precedence: u32,
}

impl AccessPolicySpec {
    /// The request that creates it; see [`AccessAppSpec::body`].
    pub fn body(&self) -> JsonValue {
        json!({
            "name": self.name,
            "decision": self.decision,
            "include": self.include,
            "precedence": self.precedence,
        })
    }
}

/// Whether a policy's decision lets its members past Access unasked.
/// Case and spacing are not a way round the rule that nothing here
/// creates one (design 8b43be21 A6, backlog bf4aad3a).
pub fn is_bypass(decision: &str) -> bool {
    decision.trim().eq_ignore_ascii_case("bypass")
}

/// The Access surface `dns.observe` reads and applies (198c5fe9),
/// measured from the Cloudflare v4 API (Access: Apps and Policies: Edit,
/// added to the root token 2026-09-16):
///   GET  /accounts/{a}/access/apps                    — every application
///   GET  /accounts/{a}/access/apps/{id}/policies      — the policies on one
///   POST /accounts/{a}/access/apps {name, domain, type, session_duration}
///   POST /accounts/{a}/access/apps/{id}/policies {name, decision, include, precedence}
///   GET  /accounts/{a}/access/apps/{id}               — one application (its `aud`)
///   GET  /accounts/{a}/access/apps/ca                 — every short-lived-certificate CA
///   POST /accounts/{a}/access/apps/{id}/ca            — generate one application's CA
/// Account-scoped: the account id comes from the zone (`zone_info`).
/// There is deliberately no update and no delete: a DRIFT application
/// is corrected FROM THE READ (fix the declaration or the dashboard),
/// and an UNDECLARED one is reported — the observer creates what is
/// declared, closed and absent, and nothing else. A policy whose
/// decision is bypass is refused by the create itself, for any caller
/// of this port. The one act that makes a bypass and deletes an
/// application is signed by David and has a port of its own,
/// [`ExceptionWrites`], which the observer does not hold.
#[async_trait]
pub trait AccessApps: Send + Sync {
    async fn access_apps(&self, account_id: &str) -> Result<Vec<AccessApp>, String>;
    /// Returns the new application's id.
    async fn create_access_app(
        &self,
        account_id: &str,
        spec: &AccessAppSpec,
    ) -> Result<String, String>;
    async fn create_access_policy(
        &self,
        account_id: &str,
        app_id: &str,
        spec: &AccessPolicySpec,
    ) -> Result<(), String>;
    /// The public key of the application's short-lived-certificate
    /// CA, or `None` when Cloudflare has generated none for it. That
    /// absence is what `cloudflared access ssh` reports as "bad ca
    /// application" (incident 55d001b0, 2026-09-23).
    async fn short_lived_ca(
        &self,
        account_id: &str,
        app_id: &str,
    ) -> Result<Option<String>, String>;
    /// Generates the application's CA; returns its public key.
    async fn create_short_lived_ca(&self, account_id: &str, app_id: &str)
    -> Result<String, String>;
}

/// The two Access writes of a signed exception (design a85730d5 Q1):
///   POST   /accounts/{a}/access/apps/{id}/policies   — one bypass for everyone
///   DELETE /accounts/{a}/access/apps/{id}
/// Apart from [`AccessApps`] so that holding the observer's port is never
/// enough to open an address or to delete a door.
#[async_trait]
pub trait ExceptionWrites: Send + Sync {
    /// Refuses, before any request, a policy that is not exactly a bypass
    /// for everyone.
    async fn create_everyone_bypass(
        &self,
        account_id: &str,
        app_id: &str,
        spec: &AccessPolicySpec,
    ) -> Result<(), String>;
    /// Refuses, before any request, an id that is not one path segment.
    async fn delete_access_app(&self, account_id: &str, app_id: &str) -> Result<(), String>;
}

/// The one shape the connector accepts: `cloudflared`'s
/// `connection.Credentials` struct with Go's default field names
/// (`connection/connection.go`, read 2026-09-16 — `[]byte` marshals
/// as standard base64, `uuid.UUID` as its string form; `Endpoint` is
/// optional on read). `cloudflared tunnel run <TunnelID>
/// --credentials-file <this>` is what consumes it.
pub fn tunnel_credentials_json(
    account_id: &str,
    tunnel_id: &str,
    tunnel_secret_b64: &str,
) -> String {
    json!({
        "AccountTag": account_id,
        "TunnelSecret": tunnel_secret_b64,
        "TunnelID": tunnel_id,
    })
    .to_string()
}

/// The `TunnelID` an installed credentials file names, if the value
/// parses as one. Anything else — empty, not JSON, a different shape
/// — is `None`, which the planner reads as "nothing of ours installed".
pub fn installed_tunnel_id(credentials_json: &str) -> Option<String> {
    serde_json::from_str::<JsonValue>(credentials_json)
        .ok()?
        .get("TunnelID")?
        .as_str()
        .map(str::to_string)
}

/// 32 random bytes, base64 — the tunnel secret cloudflared's own
/// `create` generates (`generateTunnelSecret`, 32 bytes) and the API
/// minimum ("at least 32 bytes and encoded as a base64 string").
pub fn fresh_tunnel_secret_b64() -> String {
    use rand::RngExt;
    let mut bytes = [0u8; 32];
    rand::rng().fill(&mut bytes[..]);
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

// ---------------------------------------------------------------------------
// Cloudflare adapter — the v4 API with the broker's root token
// ---------------------------------------------------------------------------

pub struct CloudflareApi {
    client: reqwest::Client,
    base: String,
    root_token: String,
}

impl CloudflareApi {
    /// `root_token` is the broker's Cloudflare root credential (k8s
    /// Secret `boss-credential-broker-root`, key `cloudflare-token`;
    /// Cloudflare Tunnel:Edit + Zone:DNS:Edit + Zone:Read), handed in
    /// by the binary from env. Held to sign requests; never logged,
    /// serialized, or included in an error.
    pub fn new(base: impl Into<String>, root_token: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            client: reqwest::Client::new(),
            base: base.into(),
            root_token: root_token.into(),
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base.trim_end_matches('/'))
    }

    /// The same, with a query whose values are encoded. A zone, tunnel
    /// or record name is rule-argument data, and joined into the URL as
    /// text a `&` or `#` in it changes which rows the root token asks
    /// for (backlog 2c6af6a8).
    fn url_with(&self, path: &str, query: &[(&str, &str)]) -> Result<String, String> {
        let url = self.url(path);
        reqwest::Url::parse_with_params(&url, query)
            .map(String::from)
            .map_err(|e| format!("GET {url}: {e}"))
    }

    /// Send, then unwrap the v4 envelope `{success, errors, result}`.
    /// EVERY failure names method + URL + status + body: Cloudflare
    /// error bodies carry codes and messages, never a secret (the only
    /// value in this exchange is the tunnel secret in OUR request), so
    /// there is no reason to drop the one thing a diagnosis needs.
    async fn call(&self, req: reqwest::RequestBuilder, what: &str) -> Result<JsonValue, String> {
        let resp = req
            .bearer_auth(&self.root_token)
            .send()
            .await
            .map_err(|e| format!("{what}: {e}"))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format!("{what} returned {status}: {}", clip(&text)));
        }
        let body: JsonValue = serde_json::from_str(&text)
            .map_err(|e| format!("{what}: not JSON ({e}): {}", clip(&text)))?;
        if body.get("success").and_then(|v| v.as_bool()) != Some(true) {
            return Err(format!("{what}: success=false: {}", clip(&text)));
        }
        Ok(body.get("result").cloned().unwrap_or(JsonValue::Null))
    }

    /// Unjudged: each port that ends here says first which policies it
    /// sends.
    async fn post_policy(
        &self,
        account_id: &str,
        app_id: &str,
        spec: &AccessPolicySpec,
    ) -> Result<(), String> {
        let url = self.url(&format!(
            "/accounts/{account_id}/access/apps/{app_id}/policies"
        ));
        self.call(
            self.client.post(&url).json(&spec.body()),
            &format!("POST {url}"),
        )
        .await
        .map(|_| ())
    }
}

#[async_trait]
impl ExceptionWrites for CloudflareApi {
    async fn create_everyone_bypass(
        &self,
        account_id: &str,
        app_id: &str,
        spec: &AccessPolicySpec,
    ) -> Result<(), String> {
        if spec.decision != "bypass" || spec.include != [json!({"everyone": {}})] {
            return Err(format!(
                "refused before any request: policy {:?} is not a bypass for everyone",
                spec.name
            ));
        }
        self.post_policy(account_id, app_id, spec).await
    }

    async fn delete_access_app(&self, account_id: &str, app_id: &str) -> Result<(), String> {
        let one_segment = !app_id.is_empty()
            && app_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-');
        if !one_segment {
            return Err(format!(
                "refused before any request: {app_id:?} is not an application id"
            ));
        }
        let url = self.url(&format!("/accounts/{account_id}/access/apps/{app_id}"));
        self.call(self.client.delete(&url), &format!("DELETE {url}"))
            .await
            .map(|_| ())
    }
}

/// Error bodies in full up to a screenful; a runaway HTML page is
/// still named by its head.
fn clip(s: &str) -> String {
    const MAX: usize = 600;
    if s.chars().count() <= MAX {
        s.to_string()
    } else {
        let head: String = s.chars().take(MAX).collect();
        format!("{head}…")
    }
}

fn tunnel_from(v: &JsonValue) -> Option<TunnelInfo> {
    Some(TunnelInfo {
        id: v.get("id")?.as_str()?.to_string(),
        name: v.get("name")?.as_str()?.to_string(),
        connections: v
            .get("connections")
            .and_then(|c| c.as_array())
            .map(Vec::len)
            .unwrap_or(0),
    })
}

#[async_trait]
impl CloudflareTunnels for CloudflareApi {
    async fn zone(&self, zone_name: &str) -> Result<ZoneInfo, String> {
        let url = self.url_with("/zones", &[("name", zone_name)])?;
        let result = self
            .call(self.client.get(&url), &format!("GET {url}"))
            .await?;
        let zone = result
            .as_array()
            .into_iter()
            .flatten()
            .find(|z| z.get("name").and_then(|v| v.as_str()) == Some(zone_name))
            .ok_or_else(|| format!("GET {url}: zone {zone_name} not visible to the root token"))?;
        let zone_id = zone
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("GET {url}: zone has no id"))?;
        let account_id = zone
            .get("account")
            .and_then(|a| a.get("id"))
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("GET {url}: zone {zone_name} carries no account.id"))?;
        Ok(ZoneInfo {
            zone_id: zone_id.to_string(),
            account_id: account_id.to_string(),
        })
    }

    async fn find_tunnel(
        &self,
        account_id: &str,
        name: &str,
    ) -> Result<Option<TunnelInfo>, String> {
        let url = self.url_with(
            &format!("/accounts/{account_id}/cfd_tunnel"),
            &[("name", name), ("is_deleted", "false")],
        )?;
        let result = self
            .call(self.client.get(&url), &format!("GET {url}"))
            .await?;
        Ok(result
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(tunnel_from)
            .find(|t| t.name == name))
    }

    async fn list_tunnels(&self, account_id: &str) -> Result<Vec<TunnelInfo>, String> {
        // `per_page` is the API's own ceiling (1000, also its default);
        // said explicitly so a default change upstream cannot quietly
        // page a tunnel out of the revoke phase's sight.
        let url = self.url(&format!(
            "/accounts/{account_id}/cfd_tunnel?is_deleted=false&per_page=1000"
        ));
        let result = self
            .call(self.client.get(&url), &format!("GET {url}"))
            .await?;
        Ok(result
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(tunnel_from)
            .collect())
    }

    async fn create_tunnel(
        &self,
        account_id: &str,
        name: &str,
        tunnel_secret_b64: &str,
    ) -> Result<String, String> {
        let url = self.url(&format!("/accounts/{account_id}/cfd_tunnel"));
        let body = json!({
            "name": name,
            "tunnel_secret": tunnel_secret_b64,
            "config_src": "local",
        });
        let result = self
            .call(self.client.post(&url).json(&body), &format!("POST {url}"))
            .await?;
        result
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| format!("POST {url}: response result carries no id"))
    }

    async fn tunnel_connections(&self, account_id: &str, tunnel_id: &str) -> Result<usize, String> {
        let url = self.url(&format!(
            "/accounts/{account_id}/cfd_tunnel/{tunnel_id}/connections"
        ));
        let result = self
            .call(self.client.get(&url), &format!("GET {url}"))
            .await?;
        Ok(result
            .as_array()
            .into_iter()
            .flatten()
            .map(|client| {
                client
                    .get("conns")
                    .and_then(|c| c.as_array())
                    .map(Vec::len)
                    .unwrap_or(0)
            })
            .sum())
    }

    async fn delete_tunnel(&self, account_id: &str, tunnel_id: &str) -> Result<bool, String> {
        let url = self.url(&format!("/accounts/{account_id}/cfd_tunnel/{tunnel_id}"));
        let resp = self
            .client
            .delete(&url)
            .bearer_auth(&self.root_token)
            .send()
            .await
            .map_err(|e| format!("DELETE {url}: {e}"))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        match status {
            s if s.is_success() => Ok(true),
            reqwest::StatusCode::NOT_FOUND => Ok(false),
            s => Err(format!("DELETE {url} returned {s}: {}", clip(&text))),
        }
    }

    async fn find_dns_record(
        &self,
        zone_id: &str,
        record_type: &str,
        name: &str,
    ) -> Result<Option<DnsRecord>, String> {
        let url = self.url_with(
            &format!("/zones/{zone_id}/dns_records"),
            &[("type", record_type), ("name", name)],
        )?;
        let result = self
            .call(self.client.get(&url), &format!("GET {url}"))
            .await?;
        Ok(result
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| {
                Some(DnsRecord {
                    id: r.get("id")?.as_str()?.to_string(),
                    name: r.get("name")?.as_str()?.to_string(),
                    record_type: r.get("type")?.as_str()?.to_string(),
                    content: r.get("content")?.as_str()?.to_string(),
                    proxied: r.get("proxied").and_then(|v| v.as_bool()).unwrap_or(false),
                })
            })
            .find(|r| r.name == name && r.record_type == record_type))
    }

    async fn create_dns_record(
        &self,
        zone_id: &str,
        record_type: &str,
        name: &str,
        content: &str,
        proxied: bool,
        comment: &str,
    ) -> Result<(), String> {
        let url = self.url(&format!("/zones/{zone_id}/dns_records"));
        let body = json!({
            "type": record_type,
            "name": name,
            "content": content,
            "proxied": proxied,
            "ttl": 1,
            "comment": comment,
        });
        self.call(self.client.post(&url).json(&body), &format!("POST {url}"))
            .await
            .map(|_| ())
    }

    async fn update_dns_record(
        &self,
        zone_id: &str,
        record_id: &str,
        content: &str,
        proxied: bool,
        comment: &str,
    ) -> Result<(), String> {
        let url = self.url(&format!("/zones/{zone_id}/dns_records/{record_id}"));
        let body = json!({ "content": content, "proxied": proxied, "comment": comment });
        self.call(self.client.patch(&url).json(&body), &format!("PATCH {url}"))
            .await
            .map(|_| ())
    }

    async fn edge_status(&self, hostname: &str, path: &str) -> Result<u16, String> {
        let url = format!("https://{hostname}{path}");
        let resp = self
            .client
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("GET {url}: {e}"))?;
        Ok(resp.status().as_u16())
    }
}

/// One page holds the whole zone or the read is refused: a zone with
/// more records than this is not a zone this deployment has, and a
/// silently truncated read would report every record past the page as
/// ABSENT. Cloudflare's per_page ceiling is far above this.
const ZONE_PAGE: usize = 1000;

#[async_trait]
impl ZoneRecords for CloudflareApi {
    async fn zone_records(&self, zone_name: &str) -> Result<Vec<JsonValue>, String> {
        let zone = self.zone(zone_name).await?;
        let url = self.url(&format!(
            "/zones/{}/dns_records?per_page={ZONE_PAGE}",
            zone.zone_id
        ));
        let result = self
            .call(self.client.get(&url), &format!("GET {url}"))
            .await?;
        let rows = result
            .as_array()
            .cloned()
            .ok_or_else(|| format!("GET {url}: result is not a list of records"))?;
        if rows.len() >= ZONE_PAGE {
            return Err(format!(
                "GET {url}: {} records fill the page — the zone is larger than one read; refusing a truncated comparison",
                rows.len()
            ));
        }
        Ok(rows)
    }

    async fn zone_info(&self, zone_name: &str) -> Result<ZoneInfo, String> {
        self.zone(zone_name).await
    }

    async fn create_record(&self, zone_id: &str, spec: &ZoneRecordSpec) -> Result<(), String> {
        let url = self.url(&format!("/zones/{zone_id}/dns_records"));
        self.call(
            self.client.post(&url).json(&record_body(spec)),
            &format!("POST {url}"),
        )
        .await
        .map(|_| ())
    }

    async fn update_record(
        &self,
        zone_id: &str,
        record_id: &str,
        spec: &ZoneRecordSpec,
    ) -> Result<(), String> {
        let url = self.url(&format!("/zones/{zone_id}/dns_records/{record_id}"));
        self.call(
            self.client.patch(&url).json(&record_body(spec)),
            &format!("PATCH {url}"),
        )
        .await
        .map(|_| ())
    }

    async fn delete_record(&self, zone_id: &str, record_id: &str) -> Result<(), String> {
        let url = self.url(&format!("/zones/{zone_id}/dns_records/{record_id}"));
        self.call(self.client.delete(&url), &format!("DELETE {url}"))
            .await
            .map(|_| ())
    }
}

/// The v4 record body — one shape for create and correct.
fn record_body(spec: &ZoneRecordSpec) -> JsonValue {
    json!({
        "type": spec.record_type,
        "name": spec.name,
        "content": spec.content,
        "proxied": spec.proxied,
        "ttl": spec.ttl,
        "comment": spec.comment,
    })
}

fn policy_from(v: &JsonValue) -> Option<AccessPolicy> {
    let text = |key: &str| {
        v.get(key)
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_string()
    };
    Some(AccessPolicy {
        id: v.get("id")?.as_str()?.to_string(),
        name: text("name"),
        decision: text("decision"),
        include: v
            .get("include")
            .and_then(JsonValue::as_array)
            .cloned()
            .unwrap_or_default(),
        precedence: v
            .get("precedence")
            .and_then(JsonValue::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or_default(),
    })
}

#[async_trait]
impl AccessApps for CloudflareApi {
    async fn access_apps(&self, account_id: &str) -> Result<Vec<AccessApp>, String> {
        let url = self.url(&format!("/accounts/{account_id}/access/apps"));
        let result = self
            .call(self.client.get(&url), &format!("GET {url}"))
            .await?;
        let rows = result
            .as_array()
            .cloned()
            .ok_or_else(|| format!("GET {url}: result is not a list of applications"))?;
        let mut apps = Vec::with_capacity(rows.len());
        for row in &rows {
            let id = row
                .get("id")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| format!("GET {url}: an application carries no id: {row}"))?
                .to_string();
            let text = |key: &str| {
                row.get(key)
                    .and_then(JsonValue::as_str)
                    .unwrap_or_default()
                    .to_string()
            };
            // The policies on THIS application, read from their own
            // endpoint rather than trusted inline: the list body's
            // `policies` is a summary whose shape has moved before.
            let purl = self.url(&format!("/accounts/{account_id}/access/apps/{id}/policies"));
            let policies = self
                .call(self.client.get(&purl), &format!("GET {purl}"))
                .await?;
            apps.push(AccessApp {
                id,
                name: text("name"),
                domain: text("domain"),
                app_type: text("type"),
                session_duration: text("session_duration"),
                policies: policies
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(policy_from)
                    .collect(),
            });
        }
        Ok(apps)
    }

    async fn create_access_app(
        &self,
        account_id: &str,
        spec: &AccessAppSpec,
    ) -> Result<String, String> {
        let url = self.url(&format!("/accounts/{account_id}/access/apps"));
        let result = self
            .call(
                self.client.post(&url).json(&spec.body()),
                &format!("POST {url}"),
            )
            .await?;
        result
            .get("id")
            .and_then(JsonValue::as_str)
            .map(str::to_string)
            .ok_or_else(|| format!("POST {url}: response result carries no id"))
    }

    async fn create_access_policy(
        &self,
        account_id: &str,
        app_id: &str,
        spec: &AccessPolicySpec,
    ) -> Result<(), String> {
        if is_bypass(&spec.decision) {
            return Err(format!(
                "refused before any request: a bypass policy ({:?}) is never created from here",
                spec.name
            ));
        }
        self.post_policy(account_id, app_id, spec).await
    }

    /// A CA names its application by `aud`, not by id, so the
    /// application is read for its `aud` and the account's CA list is
    /// matched on it. The dashboard now offers only the account-wide
    /// Access-for-Infrastructure CA, which signs nothing
    /// `cloudflared access ssh` asks for; this per-application CA is
    /// reachable through the API alone.
    async fn short_lived_ca(
        &self,
        account_id: &str,
        app_id: &str,
    ) -> Result<Option<String>, String> {
        let aurl = self.url(&format!("/accounts/{account_id}/access/apps/{app_id}"));
        let app = self
            .call(self.client.get(&aurl), &format!("GET {aurl}"))
            .await?;
        let aud = app
            .get("aud")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| format!("GET {aurl}: the application carries no aud"))?;
        let url = self.url(&format!(
            "/accounts/{account_id}/access/apps/ca?per_page=1000"
        ));
        let cas = self
            .call(self.client.get(&url), &format!("GET {url}"))
            .await?;
        // An account with no per-application CA answers `null`
        // (observation e41e3836, 2026-09-23).
        let rows = match &cas {
            JsonValue::Null => return Ok(None),
            JsonValue::Array(rows) => rows,
            other => return Err(format!("GET {url}: result is not a list of CAs: {other}")),
        };
        Ok(rows
            .iter()
            .find(|ca| ca.get("aud").and_then(JsonValue::as_str) == Some(aud))
            .and_then(|ca| ca.get("public_key").and_then(JsonValue::as_str))
            .map(str::to_string))
    }

    async fn create_short_lived_ca(
        &self,
        account_id: &str,
        app_id: &str,
    ) -> Result<String, String> {
        let url = self.url(&format!("/accounts/{account_id}/access/apps/{app_id}/ca"));
        let result = self
            .call(self.client.post(&url), &format!("POST {url}"))
            .await?;
        result
            .get("public_key")
            .and_then(JsonValue::as_str)
            .map(str::to_string)
            .ok_or_else(|| format!("POST {url}: response result carries no public_key"))
    }
}

/// `kubectl rollout restart` is a PATCH of a pod-template annotation
/// (kubectl stamps `restartedAt` with the wallclock; this stamps
/// `boss.dev/restarted-for` with the REASON, which changes exactly
/// when a new rotation asks and never reads a clock) — name-scoped
/// RBAC (`patch` on the one Deployment, boss-credential-broker.yaml),
/// the same posture as the Secret write.
#[async_trait]
impl WorkloadRestarter for KubeSecretStore {
    async fn deployment_exists(&self, namespace: &str, name: &str) -> Result<bool, String> {
        let url = format!(
            "{}/apis/apps/v1/namespaces/{namespace}/deployments/{name}",
            self.base.trim_end_matches('/')
        );
        let resp = self
            .client
            .get(&url)
            .bearer_auth(&self.bearer)
            .send()
            .await
            .map_err(|e| format!("GET {url}: {e}"))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        match status {
            s if s.is_success() => Ok(true),
            reqwest::StatusCode::NOT_FOUND => Ok(false),
            s => Err(format!("GET {url} returned {s}: {}", clip(&text))),
        }
    }

    async fn restart_deployment(
        &self,
        namespace: &str,
        name: &str,
        reason: &str,
    ) -> Result<bool, String> {
        let url = format!(
            "{}/apis/apps/v1/namespaces/{namespace}/deployments/{name}",
            self.base.trim_end_matches('/')
        );
        let resp = self
            .client
            .patch(&url)
            .bearer_auth(&self.bearer)
            .header("Content-Type", "application/strategic-merge-patch+json")
            .json(&json!({
                "spec": { "template": { "metadata": { "annotations": {
                    "boss.dev/restarted-for": reason
                } } } }
            }))
            .send()
            .await
            .map_err(|e| format!("PATCH {url}: {e}"))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        match status {
            s if s.is_success() => Ok(true),
            reqwest::StatusCode::NOT_FOUND => Ok(false),
            s => Err(format!("PATCH {url} returned {s}: {}", clip(&text))),
        }
    }
}

#[async_trait]
impl CloudflareTunnels for Unconfigured {
    async fn zone(&self, _z: &str) -> Result<ZoneInfo, String> {
        Err(self.0.clone())
    }
    async fn find_tunnel(&self, _a: &str, _n: &str) -> Result<Option<TunnelInfo>, String> {
        Err(self.0.clone())
    }
    async fn list_tunnels(&self, _a: &str) -> Result<Vec<TunnelInfo>, String> {
        Err(self.0.clone())
    }
    async fn create_tunnel(&self, _a: &str, _n: &str, _s: &str) -> Result<String, String> {
        Err(self.0.clone())
    }
    async fn tunnel_connections(&self, _a: &str, _t: &str) -> Result<usize, String> {
        Err(self.0.clone())
    }
    async fn delete_tunnel(&self, _a: &str, _t: &str) -> Result<bool, String> {
        Err(self.0.clone())
    }
    async fn find_dns_record(
        &self,
        _z: &str,
        _t: &str,
        _n: &str,
    ) -> Result<Option<DnsRecord>, String> {
        Err(self.0.clone())
    }
    async fn create_dns_record(
        &self,
        _z: &str,
        _t: &str,
        _n: &str,
        _c: &str,
        _p: bool,
        _m: &str,
    ) -> Result<(), String> {
        Err(self.0.clone())
    }
    async fn update_dns_record(
        &self,
        _z: &str,
        _r: &str,
        _c: &str,
        _p: bool,
        _m: &str,
    ) -> Result<(), String> {
        Err(self.0.clone())
    }
    async fn edge_status(&self, _h: &str, _p: &str) -> Result<u16, String> {
        Err(self.0.clone())
    }
}

#[async_trait]
impl ZoneRecords for Unconfigured {
    async fn zone_records(&self, _z: &str) -> Result<Vec<JsonValue>, String> {
        Err(self.0.clone())
    }
    async fn zone_info(&self, _z: &str) -> Result<ZoneInfo, String> {
        Err(self.0.clone())
    }
    async fn create_record(&self, _z: &str, _s: &ZoneRecordSpec) -> Result<(), String> {
        Err(self.0.clone())
    }
    async fn update_record(&self, _z: &str, _r: &str, _s: &ZoneRecordSpec) -> Result<(), String> {
        Err(self.0.clone())
    }
    async fn delete_record(&self, _z: &str, _r: &str) -> Result<(), String> {
        Err(self.0.clone())
    }
}

#[async_trait]
impl AccessApps for Unconfigured {
    async fn access_apps(&self, _a: &str) -> Result<Vec<AccessApp>, String> {
        Err(self.0.clone())
    }
    async fn create_access_app(&self, _a: &str, _s: &AccessAppSpec) -> Result<String, String> {
        Err(self.0.clone())
    }
    async fn create_access_policy(
        &self,
        _a: &str,
        _i: &str,
        _s: &AccessPolicySpec,
    ) -> Result<(), String> {
        Err(self.0.clone())
    }
    async fn short_lived_ca(&self, _a: &str, _i: &str) -> Result<Option<String>, String> {
        Err(self.0.clone())
    }
    async fn create_short_lived_ca(&self, _a: &str, _i: &str) -> Result<String, String> {
        Err(self.0.clone())
    }
}

#[async_trait]
impl WorkloadRestarter for Unconfigured {
    async fn deployment_exists(&self, _n: &str, _d: &str) -> Result<bool, String> {
        Err(self.0.clone())
    }
    async fn restart_deployment(&self, _n: &str, _d: &str, _r: &str) -> Result<bool, String> {
        Err(self.0.clone())
    }
}

// ---------------------------------------------------------------------------
// GitHub App port — the third issuer (design 76155676, backlog 81eb6d4d)
// ---------------------------------------------------------------------------

/// The three keys of Secret `boss/boss-credential-broker-root` that are
/// the GitHub App root, each paired with the env var `boss.yaml` hands
/// it to the dispatcher as (`optional: true`, the other roots' posture).
/// Placed ONCE by David — root material the estate cannot mint — and
/// read here EXACTLY: no fourth key, no fallback spelling.
pub const GITHUB_APP_ROOT_KEYS: [(&str, &str); 3] = [
    ("github-app.id", "BOSS_BROKER_GITHUB_APP_ID"),
    (
        "github-app.installation-id",
        "BOSS_BROKER_GITHUB_APP_INSTALLATION_ID",
    ),
    (
        "github-app.private-key.pem",
        "BOSS_BROKER_GITHUB_APP_PRIVATE_KEY",
    ),
];

/// The GitHub App root, whole or not at all. Holds the private key to
/// sign App JWTs and nothing else; `Debug` names the ids and never the
/// key.
pub struct GitHubAppRoot {
    app_id: u64,
    installation_id: u64,
    key: rsa::RsaPrivateKey,
}

impl std::fmt::Debug for GitHubAppRoot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHubAppRoot")
            .field("app_id", &self.app_id)
            .field("installation_id", &self.installation_id)
            .field("key", &"<redacted>")
            .finish()
    }
}

/// ASCII digits, and a number — the only spelling an App or an
/// installation id has. The installation id enters a URL path signed
/// by the App's JWT, so nothing else reaches one.
/// `what` names where the value came from (`root key github-app.id`, `rule
/// arg installation_id`), so the refusal says which one to fix.
pub fn github_id(what: &str, raw: &str) -> Result<u64, String> {
    let raw = raw.trim();
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!(
            "{what} is not ASCII digits (a GitHub App or installation id)"
        ));
    }
    raw.parse::<u64>()
        .map_err(|_| format!("{what} is not a number GitHub could have issued"))
}

impl GitHubAppRoot {
    /// Build the root from the three values as the env hands them over,
    /// in [`GITHUB_APP_ROOT_KEYS`] order. EVERY absent or empty key is
    /// named in one refusal — key and env var both — so the one human act
    /// left (placing the root) is told everything it missed at once. A
    /// PEM that is not an RSA private key (PKCS#1, as GitHub downloads
    /// it, or PKCS#8) is refused WITHOUT quoting the parser, whose error
    /// could echo what it read.
    pub fn from_values(
        app_id: Option<&str>,
        installation_id: Option<&str>,
        private_key_pem: Option<&str>,
    ) -> Result<Self, String> {
        let values = [app_id, installation_id, private_key_pem];
        let missing: Vec<String> = GITHUB_APP_ROOT_KEYS
            .iter()
            .zip(values)
            .filter(|(_, v)| v.is_none_or(|v| v.trim().is_empty()))
            .map(|((key, env), _)| format!("{key} (env {env})"))
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "credential broker unconfigured: the GitHub App root is incomplete — Secret \
                 boss/boss-credential-broker-root lacks {}. The root is placed once by David \
                 (backlog 81eb6d4d, steps_for_david), and the boss pod reads it at start",
                missing.join(", ")
            ));
        }
        let (Some(app_id), Some(installation_id), Some(pem)) =
            (app_id, installation_id, private_key_pem)
        else {
            return Err("the GitHub App root is incomplete".to_string());
        };
        let app_id = github_id(&format!("root key {}", GITHUB_APP_ROOT_KEYS[0].0), app_id)?;
        let installation_id = github_id(
            &format!("root key {}", GITHUB_APP_ROOT_KEYS[1].0),
            installation_id,
        )?;
        use rsa::pkcs1::DecodeRsaPrivateKey as _;
        use rsa::pkcs8::DecodePrivateKey as _;
        let pem = pem.trim();
        let key = rsa::RsaPrivateKey::from_pkcs1_pem(pem)
            .or_else(|_| rsa::RsaPrivateKey::from_pkcs8_pem(pem))
            .map_err(|_| {
                format!(
                    "root key {} is not an RSA private key in PEM (PKCS#1 as GitHub downloads \
                     it, or PKCS#8); the parser's own error is not repeated, because it can \
                     quote what it read",
                    GITHUB_APP_ROOT_KEYS[2].0
                )
            })?;
        Ok(Self {
            app_id,
            installation_id,
            key,
        })
    }

    pub fn app_id(&self) -> u64 {
        self.app_id
    }

    pub fn installation_id(&self) -> u64 {
        self.installation_id
    }

    /// An App JWT for `now` — see [`app_jwt`].
    pub fn jwt(&self, now: chrono::DateTime<chrono::Utc>) -> Result<String, String> {
        app_jwt(self.app_id, &self.key, now)
    }
}

/// How far an App JWT's `iat` is backdated: GitHub's own advice, so a
/// few seconds of clock drift between the broker and GitHub cannot make
/// a fresh JWT read as issued in the future.
pub const APP_JWT_BACKDATE_SECS: i64 = 60;

/// An App JWT's lifetime from `now`. GitHub refuses one whose `exp` is
/// more than ten minutes after its `iat`; `iat` is backdated one minute,
/// so nine minutes forward keeps the span at exactly ten.
pub const APP_JWT_TTL_SECS: i64 = 540;

/// The App JWT GitHub's installation-token exchange authenticates:
/// RS256 over `{"alg":"RS256","typ":"JWT"}` and `{iat, exp, iss}`, `iss`
/// the App id (a number, as GitHub issues it), `iat` backdated
/// [`APP_JWT_BACKDATE_SECS`], `exp` [`APP_JWT_TTL_SECS`] ahead — ten
/// minutes end to end, GitHub's ceiling. It authenticates AS THE APP and
/// can mint installation tokens for ten minutes, so it is a value like
/// any other: never logged, never in an error, never kept.
pub fn app_jwt(
    app_id: u64,
    key: &rsa::RsaPrivateKey,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<String, String> {
    use rsa::signature::{SignatureEncoding as _, Signer as _};
    let b64 = |bytes: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    let header = b64(br#"{"alg":"RS256","typ":"JWT"}"#);
    let iat = now.timestamp() - APP_JWT_BACKDATE_SECS;
    let claims = json!({
        "iat": iat,
        "exp": now.timestamp() + APP_JWT_TTL_SECS,
        "iss": app_id,
    });
    let claims = b64(claims.to_string().as_bytes());
    let signing_input = format!("{header}.{claims}");
    let signer = rsa::pkcs1v15::SigningKey::<rsa::sha2::Sha256>::new(key.clone());
    let signature = signer
        .try_sign(signing_input.as_bytes())
        .map_err(|_| "could not sign the GitHub App JWT with the root key".to_string())?;
    Ok(format!("{signing_input}.{}", b64(&signature.to_bytes())))
}

/// What an installation token is minted FOR and narrowed to at the
/// exchange — the consumer's declaration, as its rule row spells it.
/// Empty narrowing means "everything the installation holds", which is
/// GitHub's own default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstallationScope {
    /// WHICH installation of the App. The App (its id and private key) is
    /// the one root; an installation is per organisation — algedonic-dev
    /// today, a customer's org that installs the App on its own repos
    /// later (David, 2026-09-27). `None` is the root's own
    /// `github-app.installation-id`, the algedonic-dev installation; a
    /// consumer on another org names its installation on its rule row.
    pub installation: Option<u64>,
    /// Repository NAMES (no owner — the installation's account is the
    /// owner), as the exchange's `repositories` takes them.
    pub repositories: Vec<String>,
    /// `permission name -> read | write | admin`, as the exchange's
    /// `permissions` takes them.
    pub permissions: std::collections::BTreeMap<String, String>,
}

impl InstallationScope {
    /// The exchange body: only what is declared, so an undeclared
    /// narrowing is GitHub's default and never an empty list (which the
    /// API would read as "no repositories").
    pub fn body(&self) -> JsonValue {
        let mut body = serde_json::Map::new();
        if !self.repositories.is_empty() {
            body.insert("repositories".into(), json!(self.repositories));
        }
        if !self.permissions.is_empty() {
            body.insert("permissions".into(), json!(self.permissions));
        }
        JsonValue::Object(body)
    }

    /// `"contents:write,metadata:read"` — the scope as evidence.
    pub fn permissions_text(&self) -> String {
        self.permissions
            .iter()
            .map(|(k, v)| format!("{k}:{v}"))
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// A repository name GitHub could hold: letters, digits, `-`, `.` and
/// `_`, and never `.` or `..` — the one grammar a name must pass before
/// it reaches a URL path or an exchange body (the `forge_username`
/// precedent, backlog cd2745b2).
pub fn github_repo_name(name: &str) -> Result<&str, String> {
    let ok = !name.is_empty()
        && name.len() <= 100
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'));
    if ok {
        Ok(name)
    } else {
        Err(format!(
            "{name:?} is not a GitHub repository name (letters, digits and -._, not . or ..)"
        ))
    }
}

/// `owner/name`, each half judged by [`github_repo_name`] (an owner's
/// grammar is narrower still; this one is enough to keep a path a path).
pub fn github_repo(full: &str) -> Result<&str, String> {
    match full.split_once('/') {
        Some((owner, name))
            if github_repo_name(owner).is_ok() && github_repo_name(name).is_ok() =>
        {
            Ok(full)
        }
        _ => Err(format!(
            "{full:?} is not owner/name for a GitHub repository; it never enters a URL"
        )),
    }
}

/// The one moment an installation token exists outside its consumption
/// point: the exchange's answer. It goes into the SecretStore and
/// nowhere else — `Debug` prints its LENGTH.
#[derive(Clone)]
pub struct InstallationToken {
    pub token: String,
    pub expires_at: chrono::DateTime<chrono::Utc>,
    /// What GitHub says the token CARRIES (not what was asked): the
    /// evidence the issue step records.
    pub permissions: std::collections::BTreeMap<String, String>,
    pub repositories: Vec<String>,
}

impl std::fmt::Debug for InstallationToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstallationToken")
            .field("token_length", &self.token.len())
            .field("expires_at", &self.expires_at)
            .field("permissions", &self.permissions)
            .field("repositories", &self.repositories)
            .finish()
    }
}

/// The GitHub App surface the broker needs, measured from GitHub's REST
/// reference (api version 2022-11-28):
/// ```text
///   POST   /app/installations/{installation_id}/access_tokens  — App JWT; 201 → {token, expires_at, permissions, repositories?}
///   GET    /repos/{owner}/{repo}                                 — the token proves it can read what it exists for
///   DELETE /installation/token                                   — authenticated BY the token it ends; 204
///   GET    /installation/repositories                            — 401 once a token is dead
/// ```
/// An installation token can be revoked only by presenting it: there is
/// no revoke-by-id, so a value the broker no longer holds cannot be
/// ended early, and simply expires (one hour after its mint).
#[async_trait]
pub trait GitHubAppIssuer: Send + Sync {
    /// The DEFAULT installation — the one the root names — as an
    /// identifier, for evidence when a declaration names none.
    fn installation(&self) -> String;
    /// Exchange an App JWT for an installation token narrowed to
    /// `scope`. Anything but `201 Created` is refused, naming the status.
    async fn mint_installation_token(
        &self,
        scope: &InstallationScope,
    ) -> Result<InstallationToken, String>;
    /// Verify by effect: `GET /repos/{repo}` authenticated with `token`.
    async fn repo_readable_with(&self, token: &str, repo: &str) -> Result<bool, String>;
    /// `Ok(true)` = ended now; `Ok(false)` = GitHub no longer accepts it
    /// (expired or already revoked) — both leave it dead.
    async fn revoke_installation_token(&self, token: &str) -> Result<bool, String>;
    /// Confirm by effect that `token` authenticates nothing.
    async fn installation_token_is_dead(&self, token: &str) -> Result<bool, String>;
}

/// The public GitHub REST API, or a stub standing in for it.
pub struct GitHubApi {
    client: reqwest::Client,
    installation_read_client: reqwest::Client,
    base: String,
    root: GitHubAppRoot,
}

/// GitHub refuses a request without a User-Agent; this one names the
/// broker so the App's audit log says who asked.
const GITHUB_USER_AGENT: &str = "boss-credential-broker";

impl GitHubApi {
    pub fn new(base: impl Into<String>, root: GitHubAppRoot) -> Result<Arc<Self>, String> {
        let client = reqwest::Client::builder()
            .user_agent(GITHUB_USER_AGENT)
            .build()
            .map_err(|e| format!("http client: {e}"))?;
        // An observation is about one named endpoint, never its redirect.
        let installation_read_client = reqwest::Client::builder()
            .user_agent(GITHUB_USER_AGENT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| "installation read client unavailable".to_string())?;
        Ok(Arc::new(Self {
            client,
            installation_read_client,
            base: base.into(),
            root,
        }))
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base.trim_end_matches('/'))
    }

    fn versioned(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        req.header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
    }
}

/// `{"contents": "write", ...}` as GitHub answers it; a non-string level
/// is dropped rather than guessed.
fn permissions_of(v: Option<&JsonValue>) -> std::collections::BTreeMap<String, String> {
    v.and_then(JsonValue::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
        .collect()
}

#[async_trait]
impl installation_read::InstallationReader for GitHubApi {
    fn app_id(&self) -> Result<u64, String> {
        Ok(self.root.app_id())
    }

    fn default_installation_id(&self) -> Result<u64, String> {
        Ok(self.root.installation_id())
    }

    async fn read_installation(
        &self,
        expected: &installation_read::ExpectedInstallation,
    ) -> Result<installation_read::InstallationSnapshot, String> {
        if expected.app_id != self.root.app_id()
            || expected.installation_id == 0
            || expected.account_login.is_empty()
            || expected.account_login.trim() != expected.account_login
            || expected.account_id == Some(0)
        {
            return Err("installation selection differs from issuer or is incomplete".into());
        }
        let jwt = self.root.jwt(boss_clock_client::wall_now())?;
        let response = self
            .versioned(
                self.installation_read_client
                    .get(self.url(&format!("/app/installations/{}", expected.installation_id))),
            )
            .bearer_auth(jwt)
            .send()
            .await
            .map_err(|_| "installation GET transport unavailable".to_string())?;
        if response.status() != reqwest::StatusCode::OK {
            return Err(format!(
                "installation GET returned {}, not200",
                response.status()
            ));
        }
        let body = response
            .json::<JsonValue>()
            .await
            .map_err(|_| "installation GET200 response is unreadable JSON".to_string())?;
        installation_read::parse_snapshot(body, expected, boss_clock_client::wall_now())
    }
}

#[async_trait]
impl installation_read::InstallationReader for Unconfigured {
    fn app_id(&self) -> Result<u64, String> {
        Err(self.0.clone())
    }

    fn default_installation_id(&self) -> Result<u64, String> {
        Err(self.0.clone())
    }

    async fn read_installation(
        &self,
        _expected: &installation_read::ExpectedInstallation,
    ) -> Result<installation_read::InstallationSnapshot, String> {
        Err(self.0.clone())
    }
}

#[async_trait]
impl GitHubAppIssuer for GitHubApi {
    fn installation(&self) -> String {
        self.root.installation_id().to_string()
    }

    async fn mint_installation_token(
        &self,
        scope: &InstallationScope,
    ) -> Result<InstallationToken, String> {
        let url = self.url(&format!(
            "/app/installations/{}/access_tokens",
            scope
                .installation
                .unwrap_or_else(|| self.root.installation_id())
        ));
        let jwt = self.root.jwt(boss_clock_client::wall_now())?;
        let resp = self
            .versioned(self.client.post(&url))
            .bearer_auth(&jwt)
            .json(&scope.body())
            .send()
            .await
            .map_err(|e| format!("POST {url}: {e}"))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if status != reqwest::StatusCode::CREATED {
            // An error body is GitHub's `{message, documentation_url}`
            // and never echoes the JWT; a 2xx that is not 201 is refused
            // WITHOUT its body, which could carry a token.
            let body = if status.is_success() {
                "body withheld: a success body can carry a token".to_string()
            } else {
                clip(&text)
            };
            return Err(format!(
                "POST {url} returned {status}, not 201 Created — the exchange mints only on \
                 201, so nothing was minted: {body}"
            ));
        }
        // From here the body holds the token: no error below quotes it.
        let body: JsonValue = serde_json::from_str(&text)
            .map_err(|_| format!("POST {url}: 201 with a body that is not JSON"))?;
        let token = body
            .get("token")
            .and_then(JsonValue::as_str)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| format!("POST {url}: 201 with no token in its body"))?
            .to_string();
        let expires_at = body
            .get("expires_at")
            .and_then(JsonValue::as_str)
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.with_timezone(&chrono::Utc))
            .ok_or_else(|| format!("POST {url}: 201 with no readable expires_at"))?;
        let repositories = body
            .get("repositories")
            .and_then(JsonValue::as_array)
            .into_iter()
            .flatten()
            .filter_map(|r| r.get("name").and_then(JsonValue::as_str))
            .map(str::to_string)
            .collect();
        Ok(InstallationToken {
            token,
            expires_at,
            permissions: permissions_of(body.get("permissions")),
            repositories,
        })
    }

    async fn repo_readable_with(&self, token: &str, repo: &str) -> Result<bool, String> {
        let url = self.url(&format!("/repos/{}", github_repo(repo)?));
        let resp = self
            .versioned(self.client.get(&url))
            .header("Authorization", format!("token {token}"))
            .send()
            .await
            .map_err(|e| format!("GET {url}: {e}"))?;
        Ok(resp.status() == reqwest::StatusCode::OK)
    }

    async fn revoke_installation_token(&self, token: &str) -> Result<bool, String> {
        let url = self.url("/installation/token");
        let resp = self
            .versioned(self.client.delete(&url))
            .header("Authorization", format!("token {token}"))
            .send()
            .await
            .map_err(|e| format!("DELETE {url}: {e}"))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        match status {
            s if s.is_success() => Ok(true),
            reqwest::StatusCode::UNAUTHORIZED => Ok(false),
            s => Err(format!("DELETE {url} returned {s}: {}", clip(&text))),
        }
    }

    async fn installation_token_is_dead(&self, token: &str) -> Result<bool, String> {
        let url = self.url("/installation/repositories?per_page=1");
        let resp = self
            .versioned(self.client.get(&url))
            .header("Authorization", format!("token {token}"))
            .send()
            .await
            .map_err(|e| format!("GET {url}: {e}"))?;
        match resp.status() {
            reqwest::StatusCode::UNAUTHORIZED => Ok(true),
            s if s.is_success() => Ok(false),
            s => Err(format!(
                "GET {url} returned {s}; neither alive (2xx) nor dead (401)"
            )),
        }
    }
}

#[async_trait]
impl GitHubAppIssuer for Unconfigured {
    fn installation(&self) -> String {
        String::new()
    }
    async fn mint_installation_token(
        &self,
        _s: &InstallationScope,
    ) -> Result<InstallationToken, String> {
        Err(self.0.clone())
    }
    async fn repo_readable_with(&self, _t: &str, _r: &str) -> Result<bool, String> {
        Err(self.0.clone())
    }
    async fn revoke_installation_token(&self, _t: &str) -> Result<bool, String> {
        Err(self.0.clone())
    }
    async fn installation_token_is_dead(&self, _t: &str) -> Result<bool, String> {
        Err(self.0.clone())
    }
}

#[cfg(test)]
mod forgejo_tests {
    use super::*;
    use crate::handlers::forge_stub::{self, StubToken};

    fn leak() -> StubToken {
        StubToken::new(7, "push-20260818", "old-value-1eaked01")
    }

    /// Round-3 review of car 85b7b55f, F1c: the listing asked for one page
    /// of fifty and never paged, so the sixty-first token — the oldest,
    /// which a leaked one usually is — was simply not in the ledger every
    /// judgement read.
    #[tokio::test]
    async fn a_ledger_longer_than_one_page_is_read_to_its_end() {
        let mut tokens = vec![leak()];
        tokens.extend(forge_stub::newer_tokens(60));
        let forge = forge_stub::serve(tokens, 50).await;
        let all = ForgejoAdmin::new(forge.url.clone(), "root")
            .unwrap()
            .list_tokens("david")
            .await
            .expect("listed");
        assert_eq!(all.len(), 61);
        assert!(
            all.iter()
                .any(|t| t.id == 7 && t.token_last_eight == "1eaked01"),
            "the oldest token is in the ledger"
        );
    }

    /// A forge whose MAX_RESPONSE_ITEMS is below the page asked for answers
    /// SHORT pages with more to follow — so a short page is not the end;
    /// only an empty one is.
    #[tokio::test]
    async fn a_forge_that_clamps_the_page_below_the_ask_is_still_read_to_its_end() {
        let mut tokens = vec![leak()];
        tokens.extend(forge_stub::newer_tokens(60));
        let forge = forge_stub::serve(tokens, 30).await;
        let all = ForgejoAdmin::new(forge.url.clone(), "root")
            .unwrap()
            .list_tokens("david")
            .await
            .expect("listed");
        assert_eq!(all.len(), 61);
        assert!(all.iter().any(|t| t.id == 7));
    }

    /// A forge that answers every page with page one would otherwise be
    /// read forever, or — stopped early — as a whole ledger it is not.
    #[tokio::test]
    async fn a_forge_that_ignores_the_page_is_refused() {
        let mut tokens = vec![leak()];
        tokens.extend(forge_stub::newer_tokens(60));
        let forge = forge_stub::serve(tokens, 50).await;
        forge.state.lock().unwrap().ignores_page = true;
        let err = ForgejoAdmin::new(forge.url.clone(), "root")
            .unwrap()
            .list_tokens("david")
            .await
            .expect_err("a ledger that may be partial is refused");
        assert!(err.contains("repeats token id"), "{err}");
    }

    /// The forge's own count of the ledger disagrees with what the pages
    /// held: a token was added or revoked mid-read, or a page was lost.
    #[tokio::test]
    async fn a_ledger_that_disagrees_with_the_forges_count_is_refused() {
        let mut tokens = vec![leak()];
        tokens.extend(forge_stub::newer_tokens(60));
        let forge = forge_stub::serve(tokens, 50).await;
        forge.state.lock().unwrap().claims_total = Some(62);
        let err = ForgejoAdmin::new(forge.url.clone(), "root")
            .unwrap()
            .list_tokens("david")
            .await
            .expect_err("61 read, 62 counted");
        assert!(err.contains("counts 62"), "{err}");
    }

    /// Round-4 review of car c4cbc6b5, A2 (backlog 796d8e64): a token
    /// revoked while the listing is between pages shifts every later row
    /// one place toward the front, so the row crossing the page boundary
    /// is never read — and the pages still add up to the forge's FINAL
    /// count, which is all the empty-page check compared. Here 1059 goes
    /// after page one and 1009 slides onto page one, unread: 60 rows read,
    /// 60 counted at the end, one live token missing from the ledger.
    #[tokio::test]
    async fn a_ledger_that_moves_between_pages_is_refused() {
        let mut tokens = vec![leak()];
        tokens.extend(forge_stub::newer_tokens(60));
        let forge = forge_stub::serve(tokens, 50).await;
        forge.state.lock().unwrap().deletes_after_page_one = Some(1059);
        let err = ForgejoAdmin::new(forge.url.clone(), "root")
            .unwrap()
            .list_tokens("david")
            .await
            .expect_err("page one counted 61, page two counts 60");
        assert!(
            err.contains("page 1 counted 61 tokens and page 2 counts 60"),
            "{err}"
        );
    }

    /// Round-4 review, A1 (backlog 796d8e64): the refusal of a row the
    /// adapter cannot read had no test. Either half missing is refused —
    /// never skipped, which would read a live token as absent.
    #[tokio::test]
    async fn a_listed_row_without_an_id_or_a_name_is_refused() {
        for stray in [
            json!({"name": "no-id", "token_last_eight": "n0id0000"}),
            json!({"id": 9, "token_last_eight": "n0name00"}),
            json!({"id": "9", "name": "id-as-text", "token_last_eight": "t3xt0000"}),
        ] {
            let forge = forge_stub::serve(vec![leak()], 50).await;
            forge.state.lock().unwrap().stray_row = Some(stray.clone());
            let err = ForgejoAdmin::new(forge.url.clone(), "root")
                .unwrap()
                .list_tokens("david")
                .await
                .expect_err("a row the adapter cannot read");
            assert!(err.contains("carries no id or name"), "{stray}: {err}");
        }
    }

    /// Backlog cd2745b2 (round-4 review of c4cbc6b5, A4): `forge_user` is
    /// rule-arg data interpolated into the admin URL path, signed with the
    /// broker's root token. Percent-encoding is no defence (`%2e%2e`
    /// normalises), so a name outside the forge's own username grammar
    /// never becomes a URL at all.
    #[test]
    fn the_forge_username_grammar_is_the_forges() {
        for ok in ["david", "d", "boss-gcp", "a.b_c-d", "A1", &"x".repeat(40)] {
            assert_eq!(forge_username(ok), Ok(ok), "{ok}");
        }
        for bad in [
            "",
            "..",
            ".",
            "-david",
            "_david",
            "david-",
            "david.",
            "da--vid",
            "da._vid",
            "david/boss",
            "../../repos/david/boss",
            "%2e%2e",
            "david?x=1",
            "david#f",
            "da vid",
            "dávid",
            &"x".repeat(41),
        ] {
            let err = forge_username(bad).expect_err(bad);
            assert!(err.contains("forge_user"), "{bad}: {err}");
        }
    }

    #[tokio::test]
    async fn a_forge_user_outside_the_grammar_reaches_no_forge_route() {
        let forge = forge_stub::serve(vec![leak()], 50).await;
        let admin = ForgejoAdmin::new(forge.url.clone(), "root").unwrap();
        let user = "../../../repos/david/boss";
        admin.list_tokens(user).await.expect_err("list");
        admin
            .create_token(user, "n", &["write:repository".to_string()])
            .await
            .expect_err("mint");
        admin.delete_token(user, 7).await.expect_err("delete");
        assert!(
            forge.state.lock().unwrap().requests.is_empty(),
            "no request of any kind: {:?}",
            forge.state.lock().unwrap().requests
        );
    }

    /// Round-3 review, F1d: the DELETE path carries a NUMBER, never a
    /// string — the id is the only reference the adapter accepts.
    #[tokio::test]
    async fn a_delete_names_the_token_by_its_number() {
        let forge = forge_stub::serve(vec![leak()], 50).await;
        let admin = ForgejoAdmin::new(forge.url.clone(), "root").unwrap();
        assert!(admin.delete_token("david", 7).await.expect("deleted"));
        assert!(!admin.delete_token("david", 7).await.expect("absent"));
        assert_eq!(
            forge.deletes(),
            vec![
                "/api/v1/admin/users/david/tokens/7".to_string(),
                "/api/v1/admin/users/david/tokens/7".to_string(),
            ]
        );
    }

    // ----- the registry proof (backlog 683d7fe9) -----

    type Seen = Arc<std::sync::Mutex<Vec<String>>>;

    /// A container registry as far as the proof asks it: an upload session
    /// opens (202) for the one Basic credential it knows and is refused
    /// with `refusal` for any other; a cancel is recorded.
    async fn registry(good: &'static str, refusal: u16) -> (String, Seen) {
        use axum::extract::Path;
        use axum::http::{HeaderMap, StatusCode};
        use axum::response::IntoResponse;
        use axum::{Router, routing::delete, routing::post};

        let seen: Seen = Default::default();
        let (opened, cancelled) = (seen.clone(), seen.clone());
        let app = Router::new()
            .route(
                "/v2/{owner}/{name}/blobs/uploads/",
                post(
                    move |Path((owner, name)): Path<(String, String)>, headers: HeaderMap| {
                        let seen = opened.clone();
                        async move {
                            seen.lock().unwrap().push(format!("POST {owner}/{name}"));
                            let want = format!(
                                "Basic {}",
                                base64::engine::general_purpose::STANDARD.encode(good)
                            );
                            let got = headers
                                .get("authorization")
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or_default();
                            if got == want {
                                (
                                    StatusCode::ACCEPTED,
                                    [("docker-upload-uuid", "0a1b2c3d-session")],
                                )
                                    .into_response()
                            } else {
                                StatusCode::from_u16(refusal).unwrap().into_response()
                            }
                        }
                    },
                ),
            )
            .route(
                "/v2/{owner}/{name}/blobs/uploads/{session}",
                delete(
                    move |Path((owner, name, session)): Path<(String, String, String)>| {
                        let seen = cancelled.clone();
                        async move {
                            seen.lock()
                                .unwrap()
                                .push(format!("DELETE {owner}/{name} {session}"));
                            StatusCode::NO_CONTENT
                        }
                    },
                ),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), seen)
    }

    /// The proof is the first act of a push: a session the registry opens
    /// for this user and token, then cancelled so nothing is stored.
    #[tokio::test]
    async fn a_push_the_registry_accepts_is_opened_and_then_cancelled() {
        let (url, seen) = registry("david:fresh-token", 401).await;
        let admin = ForgejoAdmin::new(url, "root").unwrap();
        assert_eq!(
            admin
                .registry_push_accepted_with("david", "fresh-token", "david/boss")
                .await,
            Ok(true)
        );
        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                "POST david/boss".to_string(),
                "DELETE david/boss 0a1b2c3d-session".to_string(),
            ]
        );
    }

    /// A token the registry will not push with is `false`, never an error
    /// and never a yes: 401 for a dead value, 403 for one without the
    /// package write scope. No session opened, so nothing to cancel.
    #[tokio::test]
    async fn a_credential_the_registry_refuses_is_not_a_proof() {
        for refusal in [401, 403] {
            let (url, seen) = registry("david:fresh-token", refusal).await;
            let admin = ForgejoAdmin::new(url, "root").unwrap();
            assert_eq!(
                admin
                    .registry_push_accepted_with("david", "read-only-token", "david/boss")
                    .await,
                Ok(false),
                "{refusal}"
            );
            assert_eq!(*seen.lock().unwrap(), vec!["POST david/boss".to_string()]);
        }
    }

    /// Any other answer is neither: a registry that is down or strange
    /// proves nothing either way.
    #[tokio::test]
    async fn an_answer_that_is_neither_accepted_nor_refused_is_an_error() {
        let (url, _seen) = registry("david:fresh-token", 500).await;
        let err = ForgejoAdmin::new(url, "root")
            .unwrap()
            .registry_push_accepted_with("david", "other", "david/boss")
            .await
            .expect_err("a 500 is not a verdict");
        assert!(err.contains("neither a push accepted"), "{err}");
        assert!(!err.contains("other"), "no value in an error: {err}");
    }

    #[test]
    fn the_registry_image_grammar_is_owner_and_one_name() {
        for ok in ["david/boss", "david/boss-ci", "a.b/c_d.e-f", "david/b0ss"] {
            assert_eq!(registry_image(ok), Ok(ok), "{ok}");
        }
        for bad in [
            "",
            "boss",
            "david/",
            "/boss",
            "david/boss/extra",
            "david/..",
            "david/../../api/v1/repos/david/boss",
            "david/Boss",
            "david/boss?x=1",
            "david/boss#f",
            "david/bo ss",
            "david/-boss",
            "david/boss-",
            "david/bo--ss",
            "david/%2e%2e",
            "../david/boss",
        ] {
            let err = registry_image(bad).expect_err(bad);
            assert!(err.contains("verify_image"), "{bad}: {err}");
        }
    }

    /// A user or an image outside its grammar reaches no registry route —
    /// the proof carries a live push token in its Authorization header.
    #[tokio::test]
    async fn a_name_outside_its_grammar_reaches_no_registry_route() {
        let (url, seen) = registry("david:fresh-token", 401).await;
        let admin = ForgejoAdmin::new(url, "root").unwrap();
        admin
            .registry_push_accepted_with("david", "fresh-token", "david/../../api/v1/user")
            .await
            .expect_err("image");
        admin
            .registry_push_accepted_with("../david", "fresh-token", "david/boss")
            .await
            .expect_err("user");
        assert!(
            seen.lock().unwrap().is_empty(),
            "{:?}",
            seen.lock().unwrap()
        );
    }

    /// An issuer with no registry cannot answer yes: the port's default
    /// refuses, so a fake or a future issuer that never learned the proof
    /// fails a registry rotation closed.
    #[tokio::test]
    async fn an_issuer_without_a_registry_refuses_the_proof() {
        let err = Unconfigured("broker unconfigured".into())
            .registry_push_accepted_with("david", "t", "david/boss")
            .await
            .expect_err("unconfigured");
        assert_eq!(err, "broker unconfigured");
    }

    /// Backlog 3107bfb1 (review a2172ed3 of car 01872c8e): a broker
    /// client the dispatcher could not BUILD — the forge admin client, the
    /// in-cluster k8s client — fell back to Unconfigured in silence, and
    /// the first anyone heard of it was a rotation dead-lettering, days
    /// later. Every such fallback in the binary goes through
    /// [`Unconfigured::at_boot`], which says so as an error the moment it
    /// happens; an `Unconfigured` built straight from an error value is the
    /// silent shape, including a precomputed reason or wrapped constructor.
    fn directly_constructs_unconfigured(source: &str) -> bool {
        source
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .contains("Unconfigured(")
    }

    #[test]
    fn every_broker_client_the_dispatcher_could_not_build_is_said_at_boot() {
        let bin = include_str!("../bin/boss_dispatcher.rs");
        assert!(
            !directly_constructs_unconfigured(bin),
            "a broker client that could not be built falls back to Unconfigured \
             without saying so — use Unconfigured::at_boot or at_boot_if_configured"
        );
        // Control: the binary does reach for the fallback at all, so an
        // empty list above is a judgement and not a file that moved.
        assert!(bin.contains("Unconfigured::at_boot("), "the fallback moved");
    }

    #[test]
    fn optional_broker_boot_is_quiet_but_configured_failures_are_errors() {
        // Through the one capture that holds in a many-test binary
        // (backlog 8a2b216a gap 3); INFO is the fmt subscriber's own
        // default this test kept before.
        for configured in [false, true] {
            let (fallback, output) =
                boss_testing::log_capture::capture(tracing::Level::INFO, || {
                    Unconfigured::at_boot_if_configured(
                        "no in-cluster k8s credential".into(),
                        configured,
                    )
                });
            assert_eq!(fallback.0, "no in-cluster k8s credential");
            assert_eq!(output.contains("ERROR"), configured, "{output}");
            assert_eq!(
                output.contains("every rotation it serves will dead-letter"),
                configured
            );
        }
    }

    #[test]
    fn boot_pin_catches_dynamic_and_wrapped_unconfigured_construction() {
        for source in [
            "Arc::new(Unconfigured(format!(\"{e}\")))",
            "let why = error; Arc::new(Unconfigured(why))",
            "Arc::new(\n Unconfigured (why.clone()))",
        ] {
            assert!(directly_constructs_unconfigured(source), "{source}");
        }
        assert!(!directly_constructs_unconfigured(
            "Unconfigured::at_boot(why)"
        ));
        assert!(!directly_constructs_unconfigured(
            "Unconfigured::at_boot_if_configured(why, false)"
        ));
    }
}

#[cfg(test)]
mod github_tests {
    use super::*;
    use crate::handlers::github_stub::{self, APP_ID, APP_KEY, INSTALLATION_ID};

    fn api(url: &str) -> Arc<GitHubApi> {
        let root = GitHubAppRoot::from_values(
            Some(&APP_ID.to_string()),
            Some(&INSTALLATION_ID.to_string()),
            Some(&github_stub::app_key_pem()),
        )
        .expect("root");
        GitHubApi::new(url, root).expect("adapter")
    }

    /// The JWT is what GitHub's exchange checks: RS256 by the App key,
    /// `iss` the App id as a number, ten minutes end to end with `iat`
    /// backdated a minute for drift.
    #[test]
    fn the_app_jwt_is_rs256_by_the_app_key_and_lives_ten_minutes() {
        let now = chrono::Utc::now();
        let jwt = app_jwt(APP_ID, &APP_KEY, now).expect("signed");
        github_stub::judge_jwt(&jwt).expect("the stub's GitHub checks accept it");
        let claims: JsonValue = serde_json::from_slice(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(jwt.split('.').nth(1).unwrap())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(claims["iss"], json!(APP_ID));
        assert_eq!(claims["iat"], json!(now.timestamp() - 60));
        assert_eq!(claims["exp"], json!(now.timestamp() + 540));
        let other = rsa::RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 1024).unwrap();
        let forged = app_jwt(APP_ID, &other, now).unwrap();
        assert!(
            github_stub::judge_jwt(&forged).is_err(),
            "a JWT signed by any other key is refused"
        );
    }

    #[tokio::test]
    async fn a_201_exchange_yields_a_token_its_expiry_and_what_it_carries() {
        let gh = github_stub::serve(&["algedonic-dev/boss-dr"]).await;
        let scope = InstallationScope {
            installation: None,
            repositories: vec!["boss-dr".into()],
            permissions: [("contents".to_string(), "write".to_string())].into(),
        };
        let t = api(&gh.url)
            .mint_installation_token(&scope)
            .await
            .expect("minted");
        assert!(t.token.starts_with("ghs_"));
        assert!(t.expires_at > chrono::Utc::now());
        assert_eq!(t.repositories, vec!["boss-dr".to_string()]);
        assert_eq!(
            t.permissions.get("contents").map(String::as_str),
            Some("write")
        );
        let debug = format!("{t:?}");
        assert!(!debug.contains(&t.token), "Debug prints a length: {debug}");
        assert_eq!(
            gh.state.lock().unwrap().requests,
            vec![format!(
                "POST /app/installations/{INSTALLATION_ID}/access_tokens"
            )]
        );
    }

    #[tokio::test]
    async fn an_undeclared_narrowing_sends_an_empty_body_not_an_empty_list() {
        assert_eq!(InstallationScope::default().body(), json!({}));
    }

    #[tokio::test]
    async fn a_revoke_ends_the_token_and_the_death_is_read_back() {
        let gh = github_stub::serve(&["algedonic-dev/boss-dr"]).await;
        let a = api(&gh.url);
        let t = a
            .mint_installation_token(&InstallationScope::default())
            .await
            .unwrap()
            .token;
        assert!(
            a.repo_readable_with(&t, "algedonic-dev/boss-dr")
                .await
                .unwrap()
        );
        assert!(
            !a.repo_readable_with(&t, "algedonic-dev/boss")
                .await
                .unwrap()
        );
        assert!(!a.installation_token_is_dead(&t).await.unwrap());
        assert!(a.revoke_installation_token(&t).await.unwrap(), "ended now");
        assert!(a.installation_token_is_dead(&t).await.unwrap());
        assert!(
            !a.revoke_installation_token(&t).await.unwrap(),
            "a dead token answers 401: already dead, not an error"
        );
        assert!(
            !a.repo_readable_with(&t, "algedonic-dev/boss-dr")
                .await
                .unwrap()
        );
    }

    #[test]
    fn a_repo_outside_the_grammar_never_becomes_a_path() {
        for ok in ["algedonic-dev/boss-dr", "algedonic-dev/boss", "a/b.c_d"] {
            assert_eq!(github_repo(ok), Ok(ok));
        }
        for bad in [
            "boss-dr",
            "algedonic-dev/../app",
            "algedonic-dev/boss/extra",
            "../x",
            "a/b?c",
            "a/b#c",
            "a/.",
            "",
        ] {
            assert!(github_repo(bad).is_err(), "{bad}");
        }
    }
}

#[cfg(test)]
mod cloudflare_tests {
    use super::*;

    /// The credentials.json shape is pinned to cloudflared's
    /// `connection.Credentials` (Go default field names): exactly the
    /// three keys its reader needs, secret as standard base64 of 32
    /// bytes.
    #[test]
    fn credentials_json_is_the_shape_cloudflared_reads() {
        let secret = fresh_tunnel_secret_b64();
        let s = tunnel_credentials_json("acct-1", "9e0f7a9c-0000-4000-8000-000000000001", &secret);
        let v: JsonValue = serde_json::from_str(&s).unwrap();
        let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["AccountTag", "TunnelID", "TunnelSecret"]);
        assert_eq!(v["AccountTag"], "acct-1");
        assert_eq!(v["TunnelID"], "9e0f7a9c-0000-4000-8000-000000000001");
        let raw = base64::engine::general_purpose::STANDARD
            .decode(v["TunnelSecret"].as_str().unwrap())
            .expect("TunnelSecret is standard base64");
        assert_eq!(raw.len(), 32, "cloudflared requires >= 32 decoded bytes");
        assert_eq!(
            installed_tunnel_id(&s).as_deref(),
            Some("9e0f7a9c-0000-4000-8000-000000000001")
        );
    }

    #[test]
    fn two_fresh_secrets_differ() {
        assert_ne!(fresh_tunnel_secret_b64(), fresh_tunnel_secret_b64());
    }

    #[test]
    fn a_foreign_or_empty_secret_value_names_no_tunnel() {
        assert_eq!(installed_tunnel_id(""), None);
        assert_eq!(installed_tunnel_id("not json"), None);
        assert_eq!(installed_tunnel_id(r#"{"token":"x"}"#), None);
    }

    /// A Cloudflare v4 stub for the short-lived-certificate CA reads:
    /// two applications, one CA, and the CA names its application by
    /// `aud` — so the adapter must match on `aud`, never on id.
    async fn ca_stub(cas: serde_json::Value) -> String {
        use axum::extract::Path;
        use axum::{Json as AxJson, Router, routing::get, routing::post};
        let envelope = |result: serde_json::Value| {
            AxJson(json!({"success": true, "errors": [], "result": result}))
        };
        let app = Router::new()
            .route(
                "/accounts/{a}/access/apps/ca",
                get(move || {
                    let cas = cas.clone();
                    async move { envelope(cas) }
                }),
            )
            .route(
                "/accounts/{a}/access/apps/{id}",
                get(move |Path((_a, id)): Path<(String, String)>| async move {
                    envelope(json!({"id": id, "aud": format!("aud-of-{id}")}))
                }),
            )
            .route(
                "/accounts/{a}/access/apps/{id}/ca",
                post(move |Path((_a, id)): Path<(String, String)>| async move {
                    envelope(json!({"id": "ca-new", "aud": format!("aud-of-{id}"), "public_key": "ecdsa-sha2-nistp256 NEW"}))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn an_application_ca_is_found_by_its_aud_and_generated_when_absent() {
        let base = ca_stub(json!([
            {"id": "ca-1", "aud": "aud-of-app-dev", "public_key": "ecdsa-sha2-nistp256 DEV"},
        ]))
        .await;
        let api = CloudflareApi::new(base, "token");
        assert_eq!(
            api.short_lived_ca("acct", "app-dev").await.unwrap(),
            Some("ecdsa-sha2-nistp256 DEV".to_string())
        );
        assert_eq!(
            api.short_lived_ca("acct", "app-www").await.unwrap(),
            None,
            "another application's CA is not this one's"
        );
        assert_eq!(
            api.create_short_lived_ca("acct", "app-www").await.unwrap(),
            "ecdsa-sha2-nistp256 NEW"
        );
    }

    /// Measured 2026-09-23 (observation e41e3836): an account holding
    /// no per-application CA answered the list `success: true` with a
    /// result that was not a list, and the handler refused it without
    /// saying what it was. An empty account is `null`; anything else
    /// is refused QUOTING the result, so the next surprise names itself.
    #[tokio::test]
    async fn an_account_without_cas_answers_null_and_that_is_none() {
        let api = CloudflareApi::new(ca_stub(serde_json::Value::Null).await, "token");
        assert_eq!(api.short_lived_ca("acct", "app-dev").await.unwrap(), None);

        let api = CloudflareApi::new(ca_stub(json!({"surprise": 1})).await, "token");
        let err = api.short_lived_ca("acct", "app-dev").await.unwrap_err();
        assert!(err.contains(r#"{"surprise":1}"#), "{err}");
    }

    /// A name that carries query syntax is asked for whole, and a row
    /// answered under another name is not taken for it (backlog
    /// 2c6af6a8). The stub answers what a real one would to the query
    /// it was sent, beside one row nobody asked for.
    #[tokio::test]
    async fn a_name_cannot_change_the_query_it_stands_in() {
        use axum::extract::RawQuery;
        use axum::{Json as AxJson, Router, routing::get};
        let asked = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let answer = |rows: &[&str]| {
            let rows: Vec<JsonValue> = rows
                .iter()
                .map(|name| {
                    json!({"id": format!("id-of-{name}"), "name": name, "type": "CNAME",
                           "content": "c", "account": {"id": "acct"}})
                })
                .collect();
            let asked = asked.clone();
            get(move |RawQuery(query): RawQuery| async move {
                asked.lock().unwrap().push(query.unwrap_or_default());
                AxJson(json!({"success": true, "errors": [], "result": rows}))
            })
        };
        let odd = "a&name=b#c d+%2e";
        let app = Router::new()
            .route("/zones", answer(&["other", odd]))
            .route("/accounts/{a}/cfd_tunnel", answer(&["other", odd]))
            .route("/zones/{z}/dns_records", answer(&["other", odd]));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let api = CloudflareApi::new(format!("http://{addr}/"), "token");

        let id = format!("id-of-{odd}");
        assert_eq!(api.zone(odd).await.unwrap().zone_id, id);
        assert_eq!(api.find_tunnel("acct", odd).await.unwrap().unwrap().id, id);
        let record = api.find_dns_record("z", "CNAME", odd).await.unwrap();
        assert_eq!(record.unwrap().id, id);
        let encoded = "name=a%26name%3Db%23c+d%2B%252e";
        assert_eq!(
            *asked.lock().unwrap(),
            [
                encoded.to_string(),
                format!("{encoded}&is_deleted=false"),
                format!("type=CNAME&{encoded}"),
            ]
        );

        let missing = api.zone("absent.example").await.unwrap_err();
        assert!(missing.contains("not visible"), "{missing}");
    }

    /// No caller makes a bypass through this broker (design 8b43be21
    /// A6): the adapter refuses it before a request exists, whatever
    /// the case it is spelled in. The control is the same call with
    /// `allow`, which is sent.
    #[tokio::test]
    async fn a_bypass_policy_is_never_sent() {
        use axum::{Json as AxJson, Router, routing::post};
        let sent = Arc::new(std::sync::Mutex::new(Vec::<JsonValue>::new()));
        let seen = sent.clone();
        let app = Router::new().route(
            "/accounts/{a}/access/apps/{id}/policies",
            post(move |AxJson(body): AxJson<JsonValue>| {
                let seen = seen.clone();
                async move {
                    seen.lock().unwrap().push(body);
                    AxJson(json!({"success": true, "errors": [], "result": {"id": "pol"}}))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let api = CloudflareApi::new(format!("http://{addr}"), "token");
        let spec = |decision: &str| AccessPolicySpec {
            name: "p".into(),
            decision: decision.into(),
            include: vec![json!({"everyone": {}})],
            precedence: 2,
        };
        for decision in ["bypass", "Bypass", " BYPASS\n"] {
            let answer = api
                .create_access_policy("acct", "app", &spec(decision))
                .await;
            let err = answer.expect_err("a bypass is refused");
            assert!(err.contains("bypass"), "{err}");
        }
        assert!(sent.lock().unwrap().is_empty(), "{sent:?}");
        api.create_access_policy("acct", "app", &spec("allow"))
            .await
            .unwrap();
        assert_eq!(sent.lock().unwrap().len(), 1, "the control is sent");

        // The signed act's port sends one bypass for everyone, as the plan
        // printed it, and nothing wider or narrower.
        let everyone = spec("bypass");
        let mut to_one = everyone.clone();
        to_one.include = vec![json!({"email": {"email": "a@example.dev"}})];
        let mut to_two = everyone.clone();
        to_two.include.push(json!({"everyone": {}}));
        for other in [spec("allow"), spec("Bypass"), to_one, to_two] {
            let said = api.create_everyone_bypass("acct", "app", &other).await;
            assert!(said.unwrap_err().contains("not a bypass for everyone"));
        }
        assert_eq!(sent.lock().unwrap().len(), 1, "none of those is sent");
        api.create_everyone_bypass("acct", "app", &everyone)
            .await
            .unwrap();
        assert_eq!(sent.lock().unwrap()[1], everyone.body());
    }

    /// An empty id would name the account's whole list.
    #[tokio::test]
    async fn one_application_is_deleted_by_its_id() {
        use axum::{Json as AxJson, Router, http::Method, http::Uri};
        let asked = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = asked.clone();
        let app = Router::new().fallback(move |method: Method, uri: Uri| {
            seen.lock().unwrap().push(format!("{method} {uri}"));
            async { AxJson(json!({"success": true, "errors": [], "result": {"id": "x"}})) }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let api = CloudflareApi::new(format!("http://{addr}"), "token");
        for id in ["", "/", "..", "a/b", "a?b", "a%2fb"] {
            let said = api.delete_access_app("acct", id).await.unwrap_err();
            assert!(said.contains("not an application id"), "{id:?}: {said}");
        }
        assert!(asked.lock().unwrap().is_empty(), "{asked:?}");
        api.delete_access_app("acct", "f174e90a-fafe")
            .await
            .unwrap();
        assert_eq!(
            *asked.lock().unwrap(),
            ["DELETE /accounts/acct/access/apps/f174e90a-fafe"]
        );
    }
}
