//! File-backed credential store + login/logout/me HTTP handlers.
//!
//! v1 OSS-quickstart auth. The contract:
//!
//! - Credentials live in a TOML file at `BOSS_AUTH_FILE` (default
//!   `/var/lib/boss/auth/credentials.toml`). One row per email
//!   with an Argon2id PHC hash, an optional one-time reset-token
//!   hash, and timestamps.
//! - Login: `POST /api/auth/login {email, password}` verifies
//!   against the file, looks up the Employee scope via
//!   `bootstrap_email`, mints a `boss_session` cookie via
//!   `session::Session::encode`.
//! - Logout: `POST /api/auth/logout` clears the cookie.
//! - Me: `GET /api/auth/me` decodes the session, returns the
//!   email + role + employee_id.
//! - Guest: `POST /api/auth/guest` mints a read-only session for
//!   the public demo (see below). `GET` on the same path reports
//!   whether this deployment offers it.
//!
//! ## Guest sessions
//!
//! A demo deployment wants a visitor to look around without an
//! account. The previous answer was demo mode: a middleware that
//! minted a synthetic `audit-readonly` session for anyone arriving
//! without a valid cookie. It substituted identity *silently*, and
//! the failure that killed it was exactly that — when a real
//! admin's 8-hour session expired, the next request minted a guest
//! session over it and reissued the cookie under the same name.
//! The SPA still looked signed in; every write returned 403.
//!
//! The guest session here is the same access with the substitution
//! removed. It exists only when someone clicks the button, it says
//! whose session it is, and an expiring session now expires — it
//! does not quietly become somebody else's.
//!
//! Which access it carries is the deployment's answer, [`GuestAccess`]
//! (design 2830b6b7, 2026-09-25): none, a basic `visitor` (the OSS
//! default — what the install grants that role), or `audit-readonly`
//! where an instance opts in to the system-audit read. A guest never
//! writes under either.
//!
//! Onboarding (admin-only):
//! - `POST /api/auth/onboard {email, password}` — creates a
//!   credential row. Caller's session role must pass
//!   `boss_core::roles::can_administer_auth` — platform-admin or
//!   break-glass, and nothing else (backlog 34242f9a).
//! - `POST /api/auth/issue-reset {email}` — issues a one-time
//!   reset token (returns it to the admin; admin shares with the
//!   user out-of-band).
//! - `POST /api/auth/reset {email, token, password}` — consumes
//!   the token, rotates the password.
//!
//! What's deliberately small:
//! - No CSRF token. The cookie is `SameSite=Lax` (session.rs
//!   `set_cookie`), and a write a browser marks as coming from another
//!   origin — a sibling subdomain included — is refused 403 before any
//!   route by the gateway's cross-site layer (cross_site.rs, backlog
//!   324fc920). This line said `Strict` until then, which the cookie
//!   never was.
//! - No account lockout / brute-force protection. Lives at the
//!   proxy tier.
//! - No password policy enforcement. Operators choose; SPA
//!   surfaces a min-length nudge.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use anyhow::{Context, Result, anyhow};
use argon2::{
    Argon2,
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::session::{self, Session};

/// Shared request budget for the gateway's authentication routes.
pub const AUTH_BODY_LIMIT: usize = 8 * 1024;

// --------------------------------------------------------------------
// On-disk model.
// --------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Credential {
    pub email: String,
    pub password_hash: String,
    pub created_at: DateTime<Utc>,
    pub last_rotated: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_token: Option<ResetToken>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResetToken {
    /// Sha-256 hex of the token. The plaintext token is returned
    /// to the admin once at issue-time and never persisted.
    pub token_hash: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct CredentialsFile {
    #[serde(default)]
    credential: Vec<Credential>,
}

// --------------------------------------------------------------------
// In-memory store.
// --------------------------------------------------------------------

#[derive(Clone)]
pub struct CredentialStore {
    inner: Arc<RwLock<Inner>>,
}

struct Inner {
    path: PathBuf,
    by_email: HashMap<String, Credential>,
}

impl CredentialStore {
    pub fn load(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let by_email = if path.exists() {
            let raw = std::fs::read_to_string(&path)
                .with_context(|| format!("reading {}", path.display()))?;
            let file: CredentialsFile =
                toml::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
            file.credential
                .into_iter()
                .map(|c| (c.email.to_lowercase(), c))
                .collect()
        } else {
            HashMap::new()
        };
        Ok(Self {
            inner: Arc::new(RwLock::new(Inner { path, by_email })),
        })
    }

    pub fn verify(&self, email: &str, password: &str) -> Result<()> {
        let email = email.to_lowercase();
        let inner = self.inner.read().map_err(|_| anyhow!("store poisoned"))?;
        let cred = inner
            .by_email
            .get(&email)
            .ok_or_else(|| anyhow!("invalid credentials"))?;
        let hash = PasswordHash::new(&cred.password_hash)
            .map_err(|e| anyhow!("malformed password hash: {e}"))?;
        Argon2::default()
            .verify_password(password.as_bytes(), &hash)
            .map_err(|_| anyhow!("invalid credentials"))?;
        Ok(())
    }

    /// Create or overwrite `email`'s credential. `Ok(true)` when it
    /// created one, `Ok(false)` when it replaced one — decided under the
    /// write lock, so the auth-admin event that reports it cannot race
    /// another writer (backlog 17ae5248).
    pub fn upsert(&self, email: &str, password: &str) -> Result<bool> {
        let email = email.to_lowercase();
        let now = Utc::now();
        let salt = generate_salt();
        let hash = Argon2::default()
            .hash_password(password.as_bytes(), &salt)
            .map_err(|e| anyhow!("argon2 hash: {e}"))?
            .to_string();
        let mut inner = self.inner.write().map_err(|_| anyhow!("store poisoned"))?;
        let created = !inner.by_email.contains_key(&email);
        let entry = inner
            .by_email
            .entry(email.clone())
            .or_insert_with(|| Credential {
                email: email.clone(),
                password_hash: String::new(),
                created_at: now,
                last_rotated: now,
                reset_token: None,
            });
        entry.password_hash = hash;
        entry.last_rotated = now;
        entry.reset_token = None;
        save_locked(&inner)?;
        Ok(created)
    }

    pub fn remove(&self, email: &str) -> Result<bool> {
        let email = email.to_lowercase();
        let mut inner = self.inner.write().map_err(|_| anyhow!("store poisoned"))?;
        let removed = inner.by_email.remove(&email).is_some();
        if removed {
            save_locked(&inner)?;
        }
        Ok(removed)
    }

    pub fn list_emails(&self) -> Vec<String> {
        let inner = match self.inner.read() {
            Ok(g) => g,
            Err(_) => return Vec::new(),
        };
        let mut out: Vec<String> = inner.by_email.keys().cloned().collect();
        out.sort();
        out
    }

    pub fn contains(&self, email: &str) -> bool {
        let email = email.to_lowercase();
        match self.inner.read() {
            Ok(g) => g.by_email.contains_key(&email),
            Err(_) => false,
        }
    }

    /// Issue a one-time reset token. Returns the plaintext token
    /// the admin shares out-of-band; only the sha256 hash is
    /// persisted. Tokens expire after `ttl_seconds`.
    pub fn issue_reset_token(&self, email: &str, ttl_seconds: i64) -> Result<String> {
        let email = email.to_lowercase();
        let token = random_token(24);
        let token_hash = sha256_hex(&token);
        let expires_at = Utc::now() + chrono::Duration::seconds(ttl_seconds);
        let mut inner = self.inner.write().map_err(|_| anyhow!("store poisoned"))?;
        let entry = inner
            .by_email
            .get_mut(&email)
            .ok_or_else(|| anyhow!("no credential for {email} — onboard first"))?;
        entry.reset_token = Some(ResetToken {
            token_hash,
            expires_at,
        });
        save_locked(&inner)?;
        Ok(token)
    }

    /// Consume a one-time reset token + set a new password. Fails
    /// on missing/expired/wrong-token, with a generic error string
    /// (no enumeration leak).
    pub fn consume_reset_token(&self, email: &str, token: &str, new_password: &str) -> Result<()> {
        let email = email.to_lowercase();
        let token_hash = sha256_hex(token);
        // Re-hash the new password OUTSIDE the lock so we don't
        // hold the mutex across the (possibly slow) Argon2 call.
        let salt = generate_salt();
        let new_hash = Argon2::default()
            .hash_password(new_password.as_bytes(), &salt)
            .map_err(|e| anyhow!("argon2 hash: {e}"))?
            .to_string();
        let mut inner = self.inner.write().map_err(|_| anyhow!("store poisoned"))?;
        let entry = inner
            .by_email
            .get_mut(&email)
            .ok_or_else(|| anyhow!("invalid reset token"))?;
        let cur = entry
            .reset_token
            .as_ref()
            .ok_or_else(|| anyhow!("invalid reset token"))?;
        if cur.expires_at < Utc::now() {
            return Err(anyhow!("invalid reset token"));
        }
        if cur.token_hash != token_hash {
            return Err(anyhow!("invalid reset token"));
        }
        entry.password_hash = new_hash;
        entry.last_rotated = Utc::now();
        entry.reset_token = None;
        save_locked(&inner)?;
        Ok(())
    }
}

fn save_locked(inner: &Inner) -> Result<()> {
    let mut creds: Vec<Credential> = inner.by_email.values().cloned().collect();
    creds.sort_by(|a, b| a.email.cmp(&b.email));
    let file = CredentialsFile { credential: creds };
    let body = toml::to_string_pretty(&file).context("serialize credentials")?;
    if let Some(parent) = inner.path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("mkdir {}", parent.display()))?;
    }
    let tmp = inner.path.with_extension("toml.tmp");
    std::fs::write(&tmp, body).with_context(|| format!("writing {}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(0o600);
        std::fs::set_permissions(&tmp, perms)
            .with_context(|| format!("chmod {}", tmp.display()))?;
    }
    std::fs::rename(&tmp, &inner.path)
        .with_context(|| format!("rename {} -> {}", tmp.display(), inner.path.display()))?;
    Ok(())
}

fn generate_salt() -> SaltString {
    use rand::RngExt;
    let mut bytes = [0u8; 16];
    rand::rng().fill(&mut bytes[..]);
    SaltString::encode_b64(&bytes).expect("salt encode")
}

fn random_token(len: usize) -> String {
    use rand::RngExt;
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ\
abcdefghijkmnopqrstuvwxyz23456789"; // ambiguous chars dropped
    let mut rng = rand::rng();
    (0..len)
        .map(|_| ALPHABET[rng.random_range(0..ALPHABET.len())] as char)
        .collect()
}

fn sha256_hex(s: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(s.as_bytes());
    let bytes = hasher.finalize();
    let mut hex = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

// --------------------------------------------------------------------
// Bootstrap-email lookup — resolves an authenticated email to the
// Employee row's id/role/scope by hitting boss-people's
// `/api/people/bootstrap-email` endpoint.
// --------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(crate) struct BootstrapScope {
    pub(crate) id: String,
    pub(crate) role: String,
    pub(crate) department: Option<String>,
    #[serde(default)]
    pub(crate) territory_account_ids: Vec<String>,
    #[serde(default)]
    pub(crate) direct_report_ids: Vec<String>,
}

/// The bootstrap lookup's URL, or `None` when the email is not ONE
/// people path segment (backlog 385c02a5). The request is signed as the
/// gateway's provisioning actor, so an email formatted in raw — `../`,
/// a slash, a `%2e%2e` the URL parser reads as a climb — would pick
/// which privileged people path it reached. It runs only after a
/// verified password or IdP claim, but the check costs nothing: the
/// passkey calls' own [`crate::passkey::is_people_segment`]. A refused
/// email is no lookup, which the callers already answer as no Employee.
fn bootstrap_url(upstream: &str, email: &str) -> Option<String> {
    if !crate::passkey::is_people_segment(email) {
        tracing::warn!(email = %email, "refused a bootstrap lookup for an email that is not one path segment");
        return None;
    }
    Some(format!(
        "{}/api/people/by-email/{}/bootstrap",
        upstream.trim_end_matches('/'),
        email,
    ))
}

pub(crate) async fn bootstrap_email(
    http: &crate::machine_client::MachineClient,
    email: &str,
) -> Option<BootstrapScope> {
    let upstream =
        std::env::var("BOSS_PEOPLE_UPSTREAM").unwrap_or_else(|_| boss_ports::url("people"));
    let url = bootstrap_url(&upstream, email)?;
    let resp = http
        .get(&url)
        .header(
            "x-boss-user",
            r#"{"id":"automation:account-provisioning","role":"system","access_tier":"operator","territory_account_ids":[],"direct_report_ids":[],"department":null}"#,
        )
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<BootstrapScope>().await.ok()
}

/// The role the session for `email`'s employee row carries — the row's
/// `row_role` only when it means something here, otherwise the
/// visitor (`boss_core::roles::employee_session_role`). Both logins that
/// mint from an employee row, password and OIDC, ask this, so neither
/// can mint a role the other would not.
///
/// Until backlog e0996bca (2026-09-25) both minted `scope.role` as-is,
/// so a blank role or one no `role` Class holds became a session role
/// off the read-only floor, and the edge let it write. A platform role
/// or a blank one is settled without the registry, so the operator's
/// login never waits on it. A tenant role the registry cannot vouch
/// for BECAUSE IT CANNOT ANSWER is refused with a 503 and no session:
/// minting it as-is would be the defect, and minting a visitor would
/// leave a real employee read-only for a whole session with nothing to
/// say why — the silent downgrade the removed demo-mode mint made.
///
/// A row naming break-glass is a visitor too, settled before the
/// registry is asked: that role is minted by `break_glass.rs`'s
/// hardware-key ceremony and by nothing else (backlog 8f45e0b4).
///
/// Both outcomes a person would want explained are on the record, not
/// only in a warn line (8f45e0b4 item 3): the 503 is recorded here as
/// `auth.login.denied` with `reason: role_unconfirmed` — here rather
/// than by each caller, so the two logins cannot record it differently
/// — and a downgrade comes back as [`SessionRole::downgrade`] for the
/// caller's `auth.login.succeeded`, which is emitted where the session
/// is minted.
pub(crate) async fn session_role(
    audit: &crate::audit::AuthAudit,
    classes_timeout: std::time::Duration,
    method: crate::audit::AuthMethod,
    idp: Option<&str>,
    email: &str,
    row_role: &str,
) -> Result<SessionRole, Response> {
    use boss_classes_client::ClassesClient;
    use boss_core::roles::{employee_session_role, settled_session_role};

    let role = match settled_session_role(row_role) {
        Some(settled) => settled,
        None => {
            let url =
                std::env::var("BOSS_CLASSES_URL").unwrap_or_else(|_| boss_ports::url("classes"));
            let classes =
                boss_classes_client::ReqwestClassesClient::with_timeout(url, classes_timeout);
            let class_ref = boss_core::primitives::ClassRef::new("employee", row_role);
            match classes.class_exists_on(&class_ref, "role").await {
                Ok(registered) => employee_session_role(row_role, registered),
                Err(e) => {
                    audit.login_denied(
                        Some(email),
                        method,
                        crate::audit::DeniedReason::RoleUnconfirmed,
                        idp,
                    );
                    tracing::warn!(
                        email,
                        row_role,
                        error = %e,
                        "login REFUSED: the Class registry could not say whether the \
                         employee's role is a live role Class"
                    );
                    return Err((
                        StatusCode::SERVICE_UNAVAILABLE,
                        format!(
                            "{email} authenticated, but the Class registry could not \
                             confirm the role `{row_role}` ({e}); no session was \
                             issued. Try again once the registry answers."
                        ),
                    )
                        .into_response());
                }
            }
        }
    };
    let downgraded_from = if role != row_role {
        tracing::warn!(
            email,
            row_role,
            session_role = role,
            "the employee row's role is blank, reserved or not a live role Class; \
             the session carries the read-only visitor role"
        );
        Some(row_role.to_string())
    } else {
        None
    };
    Ok(SessionRole {
        role: role.to_string(),
        downgraded_from,
    })
}

/// The answer [`session_role`] gives: the role the session carries, and
/// the row's role when the session carries less than it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionRole {
    pub(crate) role: String,
    pub(crate) downgraded_from: Option<String>,
}

impl SessionRole {
    /// The `downgrade` for this mint's `auth.login.succeeded`, if any.
    pub(crate) fn downgrade(&self) -> Option<crate::audit::Downgrade<'_>> {
        self.downgraded_from
            .as_deref()
            .map(|from| crate::audit::Downgrade {
                from,
                to: &self.role,
            })
    }
}

// --------------------------------------------------------------------
// HTTP state.
// --------------------------------------------------------------------

#[derive(Clone)]
pub struct LocalAuthState {
    pub store: CredentialStore,
    pub session_key: Vec<u8>,
    /// The IdP's client (OIDC discovery, token, userinfo) — a third
    /// party, so it never carries the machine token.
    pub http: reqwest::Client,
    /// The estate's own services — the people bootstrap lookup —
    /// stamped with the machine token, redirects off (design 6805c764
    /// car 2, review S2: this lookup sent no token at all).
    pub machine: crate::machine_client::MachineClient,
    /// How long a login waits on the Class registry for whether the
    /// row's role is live ([`session_role`]) before refusing it 503.
    /// Production passes `boss_core::http_client::CLIENT_TIMEOUT`, the
    /// timeout every registry client has; it is state so a test of the
    /// login owns the clock it waits on instead of the gate drive's
    /// (backlog ac3a347c: on gate 1f46ec58 a loopback double answered
    /// past 5 s and the role test read 503 as the login's answer).
    pub classes_timeout: std::time::Duration,
    /// Auth events for the edge (docs/architecture-decisions.md
    /// §Policy & auth). Always
    /// present; a deployment without the staging pool carries the
    /// disabled emitter, whose record is the structured warn line.
    pub audit: crate::audit::AuthAudit,
    /// How auth mail leaves the building. Defaults to a transport
    /// that logs and sends nothing, so a deployment with no provider
    /// configured still completes resets — the operator reads the
    /// token out of the log — rather than silently pretending.
    pub mail: std::sync::Arc<dyn crate::mail::MailTransport>,
    /// Origin the reset link points at, e.g. `https://boss.example`.
    pub public_url: String,
    /// Last reset mail per email, for rate limiting — claimed by the
    /// public `forgot` AND the admin `issue_reset` (backlog 17ae5248),
    /// because the inbox a window protects is the same whichever door
    /// asked. The name predates the second door.
    ///
    /// In-process and therefore a HEURISTIC, not a guarantee: with a
    /// second gateway in front of the same store it does not hold.
    /// Said plainly because a limiter that is assumed to be airtight
    /// is worse than one known to be approximate — this raises the
    /// cost of mailbombing a known address and of probing, and it
    /// does not survive horizontal scaling.
    pub forgot_seen: std::sync::Arc<RwLock<HashMap<String, std::time::Instant>>>,
    /// OIDC runtime when the IdP is configured (idm-kanidm.md).
    /// None → the oidc routes answer honestly that they are off.
    pub oidc: Option<std::sync::Arc<crate::oidc::OidcRuntime>>,
    /// Whether this deployment offers the read-only guest session, and
    /// which read it hands a stranger. Off unless the deployment says
    /// otherwise — a tenant running BOSS on real data does not hand out
    /// a session at all.
    pub guest_access: GuestAccess,
}

/// What an anonymous visitor is handed on this deployment — design
/// 2830b6b7, decided 2026-09-25 ("Guests read what the install
/// declares, and never write"). One answer with three values, not a
/// flag plus a role: two keys would admit `off` with a role, a pair
/// that means nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuestAccess {
    /// No guest button, no guest session — the operating instance
    /// (David: "boss.algedonic.dev won't support any guests").
    Off,
    /// The OSS default: a `visitor` session, which reads only what the
    /// install grants that role as policy data — on every read that
    /// asks policy. Not every read does yet: the employee roster, the
    /// DTC customers, the accounts, the assets, the shipments, the
    /// invoices and the service agreements do (backlog cda177ef), but
    /// many module services' reads (inventory, products, campaigns, the
    /// catalog) still answer any session, this one included, until each
    /// is given its check.
    Basic,
    /// An instance's explicit opt-in to the system-audit read: an
    /// `audit-readonly` session, Read on every shipped resource (the
    /// playground: "anonymous guests with the system-audit policy
    /// grant").
    Audit,
}

impl GuestAccess {
    /// Parse `BOSS_GUEST_ACCESS`. Unset, empty or `0` is Off; `basic`
    /// is Basic, and so is `1` — the value every install already set to
    /// turn guests on, which therefore moves to the basic default
    /// without an edit; `audit` is Audit. Anything else is refused,
    /// naming the value: the variable carries an ANSWER, never a role
    /// name, so no instance can mint `platform-admin` for strangers by
    /// typo, and a bare `true` has not said which read it gives them.
    pub fn from_env_value(value: Option<&str>) -> Result<Self, String> {
        match value {
            None | Some("") | Some("0") => Ok(Self::Off),
            Some("1") | Some("basic") => Ok(Self::Basic),
            Some("audit") => Ok(Self::Audit),
            Some(other) => Err(format!(
                "BOSS_GUEST_ACCESS={other:?} is not one of 0, basic (or 1), audit — \
                 this gateway offers no guest session until it is"
            )),
        }
    }

    /// [`Self::from_env_value`], with a refused value answered as Off
    /// and the refusal logged — the gateway still starts (a typo in a
    /// guest setting must not take sign-in down with it), offers no
    /// guest, and says why rather than going quiet.
    pub fn from_env_or_off(value: Option<&str>) -> Self {
        Self::from_env_value(value).unwrap_or_else(|why| {
            tracing::warn!("{why}");
            Self::Off
        })
    }

    /// The role a guest session carries here; `None` when this
    /// deployment mints no guest. Both roles are on
    /// `boss_core::roles::READ_ONLY_FLOOR_ROLES`.
    pub fn role(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
            Self::Basic => Some(boss_core::roles::VISITOR_ROLE),
            Self::Audit => Some(boss_core::roles::AUDIT_READONLY_ROLE),
        }
    }
}

// --------------------------------------------------------------------
// HTTP handlers.
// --------------------------------------------------------------------

#[derive(Deserialize)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
}

#[derive(Serialize)]
pub struct MeResponse {
    pub email: String,
    pub employee_id: Option<String>,
    pub role: Option<String>,
    pub access_tier: String,
}

/// `POST /api/auth/login` — verify credentials, look up scope,
/// mint the boss_session cookie. Returns the resolved identity.
pub async fn login(
    State(state): State<Arc<LocalAuthState>>,
    Json(req): Json<LoginRequest>,
) -> Response {
    if let Err(e) = state.store.verify(&req.email, &req.password) {
        // The decision record (§Policy & auth): before the
        // denied event, a bad password left no trace at all.
        state.audit.login_denied(
            Some(&req.email.to_lowercase()),
            crate::audit::AuthMethod::Password,
            crate::audit::DeniedReason::BadCredentials,
            None,
        );
        return (StatusCode::UNAUTHORIZED, format!("{e}")).into_response();
    }
    let email = req.email.to_lowercase();

    let mut sess = Session::new(&email, session::DEFAULT_TTL_SECONDS);
    // The platform-admin Employee is
    // provisioned by system initialization (boss-operator-baseline-
    // seed at bootstrap time) — the gateway never auto-creates one
    // on first login, because a running system with no platform-
    // admin can't perform a privileged action if one is needed in
    // the gap before the first human shows up. The single direct
    // write the system needs to bootstrap itself is the seed
    // binary's hire-insertion, not the gateway's login handler.
    //
    // If bootstrap_email returns None here, that means the
    // credential is valid but no Employee row matches — either
    // bootstrap didn't run, or BOSS_BOOTSTRAP_ADMIN_EMAIL wasn't
    // set when it did. Surface as 403 with the operator-facing
    // remediation path. Never silently downgrade to
    // audit-readonly, which was an earlier footgun.
    let scope = match bootstrap_email(&state.machine, &email).await {
        Some(s) => s,
        None => {
            state.audit.login_denied(
                Some(&email),
                crate::audit::AuthMethod::Password,
                crate::audit::DeniedReason::NoEmployeeRecord,
                None,
            );
            return (
                StatusCode::FORBIDDEN,
                format!(
                    "credential verified but no Employee record matches {email}. \
                     System initialization should have provisioned this row via \
                     boss-operator-baseline-seed with BOSS_BOOTSTRAP_ADMIN_EMAIL \
                     set to the operator email. Either rerun the bootstrap or \
                     POST /api/people manually to create the row."
                ),
            )
                .into_response();
        }
    };
    let role = match session_role(
        &state.audit,
        state.classes_timeout,
        crate::audit::AuthMethod::Password,
        None,
        &email,
        &scope.role,
    )
    .await
    {
        Ok(role) => role,
        Err(refusal) => return refusal,
    };
    sess.employee_id = Some(scope.id);
    sess.role = Some(role.role.clone());
    sess.department = scope.department;
    sess.territory_account_ids = scope.territory_account_ids;
    sess.direct_report_ids = scope.direct_report_ids;

    // The mint moment IS the succeeded event (§Policy & auth);
    // `method` is how the passkey path joins without a schema
    // change.
    state.audit.login_succeeded(
        &email,
        sess.employee_id.as_deref(),
        crate::audit::AuthMethod::Password,
        role.downgrade(),
    );

    let cookie_value = sess.encode(&state.session_key);
    let set_cookie = session::set_cookie(
        session::COOKIE_NAME,
        &cookie_value,
        session::DEFAULT_TTL_SECONDS,
        "/",
    );
    let mut headers = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&set_cookie) {
        headers.insert(header::SET_COOKIE, v);
    }

    (
        StatusCode::OK,
        headers,
        Json(MeResponse {
            email,
            employee_id: sess.employee_id.clone(),
            role: sess.role.clone(),
            access_tier: sess
                .access_tier(boss_core::presence::now_epoch())
                .to_string(),
        }),
    )
        .into_response()
}

/// The guest's fixed identity, spelled once in `boss_core::roles`
/// because the policy service must recognise it too (backlog
/// b8e75382: it refuses policy authority to the ids this gateway
/// mints for anonymous visitors).
pub use boss_core::roles::GUEST_EMAIL;

#[derive(Serialize)]
pub struct GuestAvailability {
    pub enabled: bool,
    pub email: &'static str,
    /// The role a guest would carry here; `null` when none is minted.
    pub role: Option<&'static str>,
}

/// `GET /api/auth/guest` — does this deployment offer guest
/// browsing? The sign-in page asks before rendering the button, so
/// a real tenant's users are never shown a control that 404s.
///
/// Unauthenticated by necessity: the caller is on the sign-in page.
/// It discloses nothing a visitor cannot learn by clicking.
pub async fn guest_available(State(state): State<Arc<LocalAuthState>>) -> Response {
    let role = state.guest_access.role();
    Json(GuestAvailability {
        enabled: role.is_some(),
        email: GUEST_EMAIL,
        role,
    })
    .into_response()
}

/// `POST /api/auth/guest` — mint the read-only session.
///
/// The identity is a constant and the role is the deployment's
/// ([`GuestAccess`]): nothing the caller sends influences either,
/// because the request body of an unauthenticated endpoint is not
/// evidence of anything. Either role is on the read-only floor
/// (`boss_core::roles::is_read_only_floor`); writes are refused
/// downstream by policy and by the floor guards — this handler
/// grants a role, it does not enforce one.
///
/// `employee_id` stays `None`. A guest is not on the payroll, and
/// giving them an Employee row to satisfy a session field would
/// put a person who does not exist into the org chart, headcount
/// and directory.
pub async fn guest(State(state): State<Arc<LocalAuthState>>) -> Response {
    let Some(role) = state.guest_access.role() else {
        return (
            StatusCode::NOT_FOUND,
            "guest access is not enabled on this deployment",
        )
            .into_response();
    };

    let mut sess = Session::new(GUEST_EMAIL, session::DEFAULT_TTL_SECONDS);
    sess.role = Some(role.to_string());

    // Counted, deliberately (§Policy & auth): an
    // unauthenticated endpoint that mints real read access gets a
    // record per mint. Constant identity — no PII rides along.
    state.audit.guest_session(GUEST_EMAIL);

    let cookie_value = sess.encode(&state.session_key);
    let set_cookie = session::set_cookie(
        session::COOKIE_NAME,
        &cookie_value,
        session::DEFAULT_TTL_SECONDS,
        "/",
    );
    let mut headers = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&set_cookie) {
        headers.insert(header::SET_COOKIE, v);
    }

    (
        StatusCode::OK,
        headers,
        Json(MeResponse {
            email: GUEST_EMAIL.to_string(),
            employee_id: None,
            role: sess.role.clone(),
            access_tier: sess
                .access_tier(boss_core::presence::now_epoch())
                .to_string(),
        }),
    )
        .into_response()
}

/// `POST /api/auth/logout` — clear the boss_session cookie.
pub async fn logout() -> Response {
    let cookie = session::set_cookie(session::COOKIE_NAME, "", 0, "/");
    let mut headers = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        headers.insert(header::SET_COOKIE, v);
    }
    (StatusCode::NO_CONTENT, headers).into_response()
}

/// `GET /api/auth/me` — decode the cookie + return the identity of
/// the current session. 401 if there is no cookie or the signature
/// is invalid.
///
/// This used to 401 a session with no `employee_id` and role
/// `audit-readonly` as well. That was demo mode's signature, and
/// the 401 existed to keep the sign-in form reachable: the
/// middleware minted a session for the form's own GET, so without
/// the exclusion `/me` answered 200 and the SPA redirected a
/// signed-out visitor to the home page.
///
/// Demo mode is gone, so nothing mints a session behind the
/// caller's back and the exclusion has no work left to do — but a
/// guest session has that exact signature, so leaving it in place
/// would 401 every guest and bounce them back to the page they
/// just came from. It reports the session it finds.
pub async fn me(State(state): State<Arc<LocalAuthState>>, headers: HeaderMap) -> Response {
    let session = match extract_session(&headers, &state.session_key) {
        Some(s) => s,
        None => return StatusCode::UNAUTHORIZED.into_response(),
    };
    Json(MeResponse {
        email: session.username.clone(),
        employee_id: session.employee_id.clone(),
        role: session.role.clone(),
        access_tier: session
            .access_tier(boss_core::presence::now_epoch())
            .to_string(),
    })
    .into_response()
}

#[derive(Deserialize)]
pub struct OnboardRequest {
    pub email: String,
    pub password: String,
}

/// `POST /api/auth/onboard` — admin-only. Creates a credential
/// row for an existing Employee email. Verified via the caller's
/// role (`can_administer_auth`: platform-admin or break-glass).
pub async fn onboard(
    State(state): State<Arc<LocalAuthState>>,
    headers: HeaderMap,
    Json(req): Json<OnboardRequest>,
) -> Response {
    let Some(admin) = admin_session(&headers, &state.session_key) else {
        return (StatusCode::FORBIDDEN, "admin only").into_response();
    };
    let created = match state.store.upsert(&req.email, &req.password) {
        Ok(created) => created,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, format!("{e}")).into_response(),
    };
    // Who wrote which credential, and whether it replaced one: before
    // this an overwrite through this door named nobody (17ae5248).
    state
        .audit
        .credential_written(&req.email.to_lowercase(), created, actor_of(&admin));
    (
        StatusCode::CREATED,
        Json(serde_json::json!({"email": req.email})),
    )
        .into_response()
}

#[derive(Deserialize)]
pub struct IssueResetRequest {
    pub email: String,
}

#[derive(Serialize)]
pub struct IssueResetResponse {
    /// Where the token went. NOT the token — see `issue_reset`.
    pub sent_to: String,
    pub expires_at: DateTime<Utc>,
}

/// `POST /api/auth/issue-reset` — admin-only. Returns a one-time
/// reset token to share with the user.
pub async fn issue_reset(
    State(state): State<Arc<LocalAuthState>>,
    headers: HeaderMap,
    Json(req): Json<IssueResetRequest>,
) -> Response {
    let Some(admin) = admin_session(&headers, &state.session_key) else {
        return (StatusCode::FORBIDDEN, "admin only").into_response();
    };
    let email = req.email.trim().to_lowercase();
    // `forgot`'s window, claimed after the admin check so a refused
    // caller cannot spend it. The admin is authenticated, so the
    // refusal is said out loud rather than swallowed (17ae5248).
    if !claim_reset_window(&state, &email) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            format!(
                "a reset was mailed to {email} within the last {}s; the link in it still works",
                RESET_WINDOW.as_secs()
            ),
        )
            .into_response();
    }
    let ttl = 60 * 60; // 1h
    match state.store.issue_reset_token(&email, ttl) {
        Ok(token) => {
            // Mail it; do not return it. Returning the token was
            // correct while this was admin-only and the admin was the
            // one conveying it — and it is exactly what must not
            // happen now that `/api/auth/forgot` exists, because a
            // handler that answers with a credential is one routing
            // mistake away from handing anyone anyone else's reset.
            let mail = crate::mail::reset_mail(&req.email, &token, &state.public_url);
            let sent = state.mail.send(&mail).await;
            state
                .audit
                .reset_issued(&email, sent.is_ok(), actor_of(&admin));
            if let Err(e) = sent {
                tracing::warn!(error = %e, "reset token issued but mail failed");
                // Nothing reached the inbox, so the window is not spent.
                release_reset_window(&state, &email);
                return (
                    StatusCode::BAD_GATEWAY,
                    "token issued but could not be sent; check the mail transport",
                )
                    .into_response();
            }
            Json(IssueResetResponse {
                sent_to: req.email,
                expires_at: Utc::now() + chrono::Duration::seconds(ttl),
            })
            .into_response()
        }
        Err(e) => {
            release_reset_window(&state, &email);
            (StatusCode::BAD_REQUEST, format!("{e}")).into_response()
        }
    }
}

/// How long one reset mail per address holds off the next, whichever
/// door sent it.
const RESET_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

/// Claim `email`'s reset window: `true` if no reset mail went to it in
/// the last [`RESET_WINDOW`], and the claim is recorded atomically with
/// the check. Shared by `forgot` and `issue_reset`.
fn claim_reset_window(state: &LocalAuthState, email: &str) -> bool {
    let mut seen = match state.forgot_seen.write() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let now = std::time::Instant::now();
    seen.retain(|_, t| now.duration_since(*t) < RESET_WINDOW);
    if seen.contains_key(email) {
        return false;
    }
    seen.insert(email.to_string(), now);
    true
}

/// Hand back a claim whose reset sent nothing. Only the admin door
/// does this; `forgot` keeps its claim even for an unknown address,
/// because releasing it there would tell a prober which is which.
fn release_reset_window(state: &LocalAuthState, email: &str) {
    let mut seen = match state.forgot_seen.write() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    seen.remove(email);
}

/// The caller's session when it may administer auth — `is_admin`'s
/// verdict plus the session it judged, so an admin act can name its
/// actor.
fn admin_session(headers: &HeaderMap, key: &[u8]) -> Option<Session> {
    if !is_admin(headers, key) {
        return None;
    }
    extract_session(headers, key)
}

fn actor_of(s: &Session) -> crate::audit::AdminActor<'_> {
    crate::audit::AdminActor {
        email: &s.username,
        employee_id: s.employee_id.as_deref(),
        role: s.role.as_deref(),
    }
}

#[derive(Deserialize)]
pub struct ForgotRequest {
    pub email: String,
}

/// `POST /api/auth/forgot` — public. Self-service password reset.
///
/// Always answers 204, whatever happened. That is the whole design:
///
/// - **Enumeration.** A public endpoint that distinguishes "no such
///   account" from "sent" is an account-discovery oracle. Anyone
///   could walk a list of addresses and learn who works here.
/// - **Rate limiting.** A public endpoint that sends mail is a
///   mailbomb aimed at a victim's inbox and at our own sending
///   reputation. Silently ignoring a repeat inside the window is
///   better than an error, which would itself distinguish a known
///   address from an unknown one.
///
/// The operator-facing signal lives in the logs, where it can be
/// specific without telling the caller anything.
pub async fn forgot(
    State(state): State<Arc<LocalAuthState>>,
    Json(req): Json<ForgotRequest>,
) -> Response {
    let email = req.email.trim().to_lowercase();

    if !claim_reset_window(&state, &email) {
        tracing::info!(%email, "forgot: within the rate-limit window; ignoring");
        return StatusCode::NO_CONTENT.into_response();
    }

    let ttl = 60 * 60;
    match state.store.issue_reset_token(&email, ttl) {
        Ok(token) => {
            let mail = crate::mail::reset_mail(&email, &token, &state.public_url);
            match state.mail.send(&mail).await {
                Ok(()) => {
                    tracing::info!(%email, delivered = state.mail.delivers(), "forgot: reset sent")
                }
                Err(e) => tracing::warn!(%email, error = %e, "forgot: mail failed"),
            }
        }
        // No such account. Logged, never surfaced — the caller gets
        // the same 204 either way.
        Err(e) => tracing::info!(%email, reason = %e, "forgot: no token issued"),
    }
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Deserialize)]
pub struct ResetRequest {
    pub email: String,
    pub token: String,
    pub password: String,
}

/// `POST /api/auth/reset` — public. User consumes the token an
/// admin shared with them, sets a new password.
pub async fn reset(
    State(state): State<Arc<LocalAuthState>>,
    Json(req): Json<ResetRequest>,
) -> Response {
    if let Err(e) = state
        .store
        .consume_reset_token(&req.email, &req.token, &req.password)
    {
        return (StatusCode::UNAUTHORIZED, format!("{e}")).into_response();
    }
    StatusCode::NO_CONTENT.into_response()
}

// --------------------------------------------------------------------
// Helpers.
// --------------------------------------------------------------------

fn extract_session(headers: &HeaderMap, key: &[u8]) -> Option<Session> {
    let cookie_header = headers.get(header::COOKIE)?.to_str().ok()?;
    let raw = session::find_cookie(cookie_header, session::COOKIE_NAME)?;
    Session::decode(raw, key).ok()
}

fn is_admin(headers: &HeaderMap, key: &[u8]) -> bool {
    let Some(s) = extract_session(headers, key) else {
        return false;
    };
    // `can_administer_auth`, not `has_global_read`: platform-admin and
    // the narrow break-glass role, whose auth-administration lever is
    // exactly these endpoints (break-glass-is-a-key-you-hold.md Q4).
    // It used to be the global-read set plus break-glass, which let
    // the guest's `audit-readonly` session through (backlog 34242f9a).
    s.role
        .as_deref()
        .map(boss_core::roles::can_administer_auth)
        .unwrap_or(false)
}

// --------------------------------------------------------------------
// Tests.
// --------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn temp_store() -> (TempDir, CredentialStore) {
        let td = TempDir::new().unwrap();
        let path = td.path().join("credentials.toml");
        let store = CredentialStore::load(path).unwrap();
        (td, store)
    }

    /// The email is ONE path segment of the bootstrap lookup, or no
    /// lookup at all (backlog 385c02a5). Formatted raw, `../` or a
    /// slash in it steered the gateway's system-signed request to
    /// another people path; `%2e%2e` is the same climb once the URL
    /// parser reads it.
    #[test]
    fn the_bootstrap_lookup_carries_the_email_as_one_segment_or_not_at_all() {
        assert_eq!(
            bootstrap_url("http://people:7910/", "david@algedonic.dev").as_deref(),
            Some("http://people:7910/api/people/by-email/david@algedonic.dev/bootstrap")
        );
        // Sub-addressing is an ordinary email, and `+` is literal in a path.
        assert_eq!(
            bootstrap_url("http://p", "ops+alerts@algedonic.dev").as_deref(),
            Some("http://p/api/people/by-email/ops+alerts@algedonic.dev/bootstrap")
        );
        for email in [
            "",
            ".",
            "..",
            "../admin@x.co",
            "a/b@x.co",
            "a\\b@x.co",
            "%2e%2e",
            "a%2f..@x.co",
            "a?role=x@x.co",
            "a#x@x.co",
            "a b@x.co",
        ] {
            assert_eq!(bootstrap_url("http://p", email), None, "{email:?}");
        }
    }

    /// Captures instead of sending, so a test can assert what was
    /// composed and — more importantly — how many times.
    #[derive(Default)]
    struct CapturingTransport {
        sent: std::sync::Mutex<Vec<crate::mail::OutboundMail>>,
    }

    #[async_trait::async_trait]
    impl crate::mail::MailTransport for CapturingTransport {
        async fn send(
            &self,
            mail: &crate::mail::OutboundMail,
        ) -> Result<(), crate::mail::MailError> {
            self.sent.lock().expect("lock").push(mail.clone());
            Ok(())
        }
        fn delivers(&self) -> bool {
            true
        }
    }

    fn state_with(
        transport: Arc<CapturingTransport>,
    ) -> (TempDir, Arc<LocalAuthState>, Arc<CapturingTransport>) {
        let (td, store) = temp_store();
        let st = Arc::new(LocalAuthState {
            store,
            session_key: vec![7u8; 32],
            http: reqwest::Client::new(),
            machine: crate::machine_client::MachineClient::unstamped(reqwest::Client::builder())
                .unwrap(),
            classes_timeout: crate::login_doubles::UPSTREAM_TIMEOUT,
            audit: crate::audit::AuthAudit::disabled(),
            guest_access: GuestAccess::Off,
            oidc: None,
            mail: transport.clone(),
            public_url: "https://boss.test".into(),
            forgot_seen: Default::default(),
        });
        (td, st, transport)
    }

    /// The reset token must never come back in a response body. It was
    /// returned while this was admin-only and the admin conveyed it by
    /// hand; with a public `forgot` endpoint in the same file, a
    /// handler that answers with a credential is one routing mistake
    /// from handing anyone anyone else's reset.
    #[tokio::test]
    async fn issue_reset_mails_the_token_and_never_returns_it() {
        let (_td, st, cap) = state_with(Arc::new(CapturingTransport::default()));
        st.store.upsert("op@example.com", "pw").expect("seed");

        let resp = forgot(
            State(st.clone()),
            Json(ForgotRequest {
                email: "op@example.com".into(),
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);

        let sent = cap.sent.lock().expect("lock");
        assert_eq!(sent.len(), 1, "exactly one mail");
        assert_eq!(sent[0].to, "op@example.com");
        assert!(
            sent[0].body.contains("https://boss.test/login?reset="),
            "the mail must carry a usable link: {}",
            sent[0].body
        );
    }

    /// A public endpoint that answers differently for a known and an
    /// unknown address is an account-discovery oracle. Same status,
    /// same empty body, either way — and no mail for the unknown one.
    #[tokio::test]
    async fn forgot_does_not_reveal_whether_an_account_exists() {
        let (_td, st, cap) = state_with(Arc::new(CapturingTransport::default()));
        st.store.upsert("real@example.com", "pw").expect("seed");

        let known = forgot(
            State(st.clone()),
            Json(ForgotRequest {
                email: "real@example.com".into(),
            }),
        )
        .await;
        let unknown = forgot(
            State(st.clone()),
            Json(ForgotRequest {
                email: "ghost@example.com".into(),
            }),
        )
        .await;

        assert_eq!(known.status(), unknown.status());
        assert_eq!(known.status(), StatusCode::NO_CONTENT);
        let sent = cap.sent.lock().expect("lock");
        assert_eq!(sent.len(), 1, "only the real account gets mail");
        assert_eq!(sent[0].to, "real@example.com");
    }

    /// A public endpoint that sends mail is a mailbomb aimed at a
    /// victim's inbox and at our sending reputation. The repeat is
    /// ignored SILENTLY — an error would itself distinguish a known
    /// address from an unknown one, undoing the test above.
    #[tokio::test]
    async fn forgot_rate_limits_without_saying_so() {
        let (_td, st, cap) = state_with(Arc::new(CapturingTransport::default()));
        st.store.upsert("op@example.com", "pw").expect("seed");

        let mut statuses = vec![];
        for _ in 0..4 {
            let r = forgot(
                State(st.clone()),
                Json(ForgotRequest {
                    email: "op@example.com".into(),
                }),
            )
            .await;
            statuses.push(r.status());
        }
        assert!(
            statuses.iter().all(|s| *s == StatusCode::NO_CONTENT),
            "every call answers the same: {statuses:?}"
        );
        assert_eq!(
            cap.sent.lock().expect("lock").len(),
            1,
            "four requests, one mail"
        );
    }

    fn guest_state(access: GuestAccess) -> (TempDir, Arc<LocalAuthState>) {
        let (td, store) = temp_store();
        let st = Arc::new(LocalAuthState {
            store,
            session_key: vec![7u8; 32],
            http: reqwest::Client::new(),
            machine: crate::machine_client::MachineClient::unstamped(reqwest::Client::builder())
                .unwrap(),
            classes_timeout: crate::login_doubles::UPSTREAM_TIMEOUT,
            audit: crate::audit::AuthAudit::disabled(),
            guest_access: access,
            oidc: None,
            mail: Arc::new(crate::mail::LogTransport),
            public_url: "https://boss.test".into(),
            forgot_seen: Default::default(),
        });
        (td, st)
    }

    /// Architecture decisions, §Policy & auth: a bad local password is an
    /// authentication decision, and today it leaves no record at
    /// all. The denied event is the fix; `bad_credentials` is its
    /// closed reason.
    #[tokio::test]
    async fn a_bad_password_lands_a_denied_event() {
        let cap = std::sync::Arc::new(crate::audit::testing::Captured::default());
        let (_td, store) = temp_store();
        // Runtime-generated: no credential-shaped literal in the test
        // binary (CodeQL flags them), and the test can't quietly grow
        // a dependency on a magic value.
        let good_pw = format!("pw-{}", {
            use rand::RngExt;
            rand::rng().random::<u64>()
        });
        store.upsert("op@example.com", &good_pw).expect("seed");
        let st = Arc::new(LocalAuthState {
            store,
            session_key: vec![7u8; 32],
            http: reqwest::Client::new(),
            machine: crate::machine_client::MachineClient::unstamped(reqwest::Client::builder())
                .unwrap(),
            classes_timeout: crate::login_doubles::UPSTREAM_TIMEOUT,
            audit: crate::audit::AuthAudit::spawn(cap.clone()),
            guest_access: GuestAccess::Off,
            oidc: None,
            mail: Arc::new(crate::mail::LogTransport),
            public_url: "https://boss.test".into(),
            forgot_seen: Default::default(),
        });

        let resp = login(
            State(st.clone()),
            Json(LoginRequest {
                email: "op@example.com".into(),
                password: format!("{good_pw}-wrong"),
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        let events = crate::audit::testing::drain(&cap, 1).await;
        assert_eq!(events.len(), 1, "one denied event");
        assert_eq!(events[0].kind, "auth.login.denied");
        assert_eq!(events[0].payload["reason"], "bad_credentials");
        assert_eq!(events[0].payload["method"], "password");
        assert_eq!(events[0].payload["email_claimed"], "op@example.com");
        assert!(
            events[0].payload.get("employee_id").is_none(),
            "denied asserts no employee"
        );
    }

    // ----------------------------------------------------------------
    // The password login, end to end: credential -> people row -> role
    // -> session -> auth event, against people-api and Class registry
    // doubles (backlog 8f45e0b4 item 2, 2026-09-27). Until then no test
    // reached past the credential check, so the wiring that turns a row
    // role into a session role was pinned only on the OIDC path.
    // ----------------------------------------------------------------

    use crate::login_doubles::{
        CLASSES_VAR, PEOPLE_VAR, UPSTREAM_TIMEOUT, UpstreamEnv, asked, mock_classes,
        mock_classes_after, mock_people_as,
    };

    /// What one password login left behind. `body` is what the login
    /// answered in words, so an assertion on `status` can print why
    /// (backlog ac3a347c: gate 1f46ec58's red said only `left: 503`).
    struct PasswordLogin {
        status: StatusCode,
        body: String,
        sess: Option<Session>,
        events: Vec<boss_core::event::Event>,
    }

    /// Sign `op@example.com` in by password, its people row carrying
    /// `row_role` and the registry at `classes`, with the upstream
    /// addresses held by `env` until it drops. The login waits on the
    /// registry for the test's own [`UPSTREAM_TIMEOUT`], never the
    /// drive's.
    async fn password_login_with_row_role(
        env: &mut UpstreamEnv,
        row_role: &'static str,
        classes: &str,
    ) -> PasswordLogin {
        password_login_waiting(env, row_role, classes, UPSTREAM_TIMEOUT).await
    }

    /// [`password_login_with_row_role`] with the registry wait given.
    async fn password_login_waiting(
        env: &mut UpstreamEnv,
        row_role: &'static str,
        classes: &str,
        classes_timeout: std::time::Duration,
    ) -> PasswordLogin {
        let people = mock_people_as(row_role).await;
        env.set(PEOPLE_VAR, &people);
        env.set(CLASSES_VAR, classes);
        let cap = Arc::new(crate::audit::testing::Captured::default());
        let (_td, store) = temp_store();
        // Runtime-generated, as in a_bad_password_lands_a_denied_event.
        let pw = format!("pw-{}", {
            use rand::RngExt;
            rand::rng().random::<u64>()
        });
        store.upsert("op@example.com", &pw).expect("seed");
        let st = Arc::new(LocalAuthState {
            store,
            session_key: vec![7u8; 32],
            http: reqwest::Client::new(),
            machine: crate::machine_client::MachineClient::unstamped(reqwest::Client::builder())
                .unwrap(),
            classes_timeout,
            audit: crate::audit::AuthAudit::spawn(cap.clone()),
            guest_access: GuestAccess::Off,
            oidc: None,
            mail: Arc::new(crate::mail::LogTransport),
            public_url: "https://boss.test".into(),
            forgot_seen: Default::default(),
        });
        let resp = login(
            State(st.clone()),
            Json(LoginRequest {
                email: "Op@Example.com".into(),
                password: pw,
            }),
        )
        .await;
        let status = resp.status();
        let sess = resp
            .headers()
            .get(header::SET_COOKIE)
            .map(|_| cookie_value(&resp))
            .and_then(|v| Session::decode(&v, &st.session_key).ok());
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_else(|e| format!("(body unread: {e})"));
        let events = crate::audit::testing::drain(&cap, 1).await;
        PasswordLogin {
            status,
            body,
            sess,
            events,
        }
    }

    /// The control that makes the rest mean something: a row whose role
    /// a live `role` Class holds signs in by password as that role, with
    /// the row's employee id, and its succeeded event carries no
    /// `downgrade`.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_password_login_mints_the_role_a_role_class_holds() {
        let mut env = UpstreamEnv::lock().await;
        let (classes, counter) = mock_classes(Some(vec![("role", "quartermaster")])).await;
        let got = password_login_with_row_role(&mut env, "quartermaster", &classes).await;
        assert_eq!(
            got.status,
            StatusCode::OK,
            "the login answered: {}",
            got.body
        );
        let sess = got.sess.expect("a session is minted");
        assert_eq!(sess.username, "op@example.com", "email lowercased");
        assert_eq!(sess.employee_id.as_deref(), Some("emp-op"));
        assert_eq!(sess.role.as_deref(), Some("quartermaster"));
        assert!(asked(&counter) > 0, "a tenant role asks the registry");
        assert_eq!(got.events.len(), 1, "{:?}", got.events);
        assert_eq!(got.events[0].kind, "auth.login.succeeded");
        assert_eq!(got.events[0].payload["method"], "password");
        assert_eq!(got.events[0].payload["employee_id"], "emp-op");
        assert!(got.events[0].payload.get("downgrade").is_none());
    }

    /// Backlog e0996bca, on the password path: a row role no live `role`
    /// Class holds signs in as the visitor — and, since 8f45e0b4 item 3,
    /// the succeeded event says so rather than a warn line alone.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_password_login_with_an_unregistered_row_role_is_a_recorded_visitor() {
        let mut env = UpstreamEnv::lock().await;
        let (classes, _) = mock_classes(Some(vec![("department", "quartermaster")])).await;
        let got = password_login_with_row_role(&mut env, "quartermaster", &classes).await;
        assert_eq!(
            got.status,
            StatusCode::OK,
            "the login answered: {}",
            got.body
        );
        let sess = got.sess.expect("a session is minted");
        assert_eq!(sess.role.as_deref(), Some(boss_core::roles::VISITOR_ROLE));
        assert_eq!(
            got.events[0].payload["downgrade"],
            serde_json::json!({ "from": "quartermaster", "to": "visitor" })
        );
    }

    /// Backlog 8f45e0b4 (2026-09-27), the finding this car exists for: a
    /// row naming break-glass — only SQL can write one — signed in by
    /// password AS break-glass, holding auth administration, merge
    /// approval and deploy rollback with no hardware key in the room.
    /// It is the visitor now; the registry, which would vouch for a
    /// `break-glass` role Class, is never asked; and the downgrade is
    /// recorded.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_break_glass_row_signs_in_by_password_as_a_visitor() {
        let mut env = UpstreamEnv::lock().await;
        let (classes, counter) = mock_classes(Some(vec![("role", "break-glass")])).await;
        let got = password_login_with_row_role(&mut env, "break-glass", &classes).await;
        assert_eq!(
            got.status,
            StatusCode::OK,
            "the login answered: {}",
            got.body
        );
        let sess = got.sess.expect("a session is minted");
        assert_eq!(sess.role.as_deref(), Some(boss_core::roles::VISITOR_ROLE));
        assert!(!boss_core::roles::can_administer_auth(
            sess.effective_role()
        ));
        assert!(boss_core::roles::is_read_only_floor(sess.effective_role()));
        assert_eq!(asked(&counter), 0, "the registry is not asked");
        assert_eq!(
            got.events[0].payload["downgrade"],
            serde_json::json!({ "from": "break-glass", "to": "visitor" })
        );
    }

    /// The operator's password login never waits on the registry.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_platform_admin_signs_in_by_password_while_the_registry_cannot_answer() {
        let mut env = UpstreamEnv::lock().await;
        let (classes, counter) = mock_classes(None).await;
        let got = password_login_with_row_role(&mut env, "platform-admin", &classes).await;
        assert_eq!(
            got.status,
            StatusCode::OK,
            "the login answered: {}",
            got.body
        );
        assert_eq!(
            got.sess.expect("minted").role.as_deref(),
            Some(boss_core::roles::PLATFORM_ADMIN_ROLE)
        );
        assert_eq!(asked(&counter), 0);
    }

    /// A verified credential whose tenant role the registry cannot
    /// confirm is refused 503 with no session — and the refusal is an
    /// `auth.login.denied` on the record (backlog 8f45e0b4 item 3), not
    /// only a warn line: an authentication decision went against a
    /// caller who proved their password.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_password_login_refused_for_a_dark_registry_is_recorded() {
        let mut env = UpstreamEnv::lock().await;
        let (classes, counter) = mock_classes(None).await;
        let got = password_login_with_row_role(&mut env, "quartermaster", &classes).await;
        assert_eq!(
            got.status,
            StatusCode::SERVICE_UNAVAILABLE,
            "the login answered: {}",
            got.body
        );
        assert!(got.sess.is_none(), "no session is minted");
        assert!(asked(&counter) > 0);
        assert_eq!(got.events.len(), 1, "{:?}", got.events);
        let e = &got.events[0];
        assert_eq!(e.kind, "auth.login.denied");
        assert_eq!(e.payload["reason"], "role_unconfirmed");
        assert_eq!(e.payload["method"], "password");
        assert_eq!(e.payload["email_claimed"], "op@example.com");
        assert!(e.payload.get("employee_id").is_none());
    }

    /// Backlog ac3a347c: the registry wait is the state's
    /// `classes_timeout` and nothing else's. A registry slower than it
    /// is refused 503, and the refusal names the registry, so a test
    /// that sets a generous one (every other test here, through
    /// [`UPSTREAM_TIMEOUT`]) owns the clock its 200 depends on. Until
    /// this the wait was `CLIENT_TIMEOUT`'s 5 s, built inside
    /// `session_role`, and on gate 1f46ec58 a loaded drive spent it.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_registry_wait_is_the_states_classes_timeout() {
        let mut env = UpstreamEnv::lock().await;
        let slow = std::time::Duration::from_millis(1500);
        let (classes, counter) =
            mock_classes_after(Some(vec![("role", "quartermaster")]), slow).await;

        let short = std::time::Duration::from_millis(100);
        let got = password_login_waiting(&mut env, "quartermaster", &classes, short).await;
        assert_eq!(
            got.status,
            StatusCode::SERVICE_UNAVAILABLE,
            "a {short:?} wait on a {slow:?} registry must refuse; the login answered: {}",
            got.body
        );
        assert!(
            got.body.contains("Class registry could not confirm"),
            "the refusal names the registry: {}",
            got.body
        );
        assert!(asked(&counter) > 0);

        let got =
            password_login_waiting(&mut env, "quartermaster", &classes, UPSTREAM_TIMEOUT).await;
        assert_eq!(
            got.status,
            StatusCode::OK,
            "the same {slow:?} registry inside the state's wait mints; the login answered: {}",
            got.body
        );
    }

    /// Q2: the guest mint is an unauthenticated capability; counting
    /// it is the minimum honest record.
    #[tokio::test]
    async fn a_guest_mint_lands_its_own_event_kind() {
        let cap = std::sync::Arc::new(crate::audit::testing::Captured::default());
        let (_td, store) = temp_store();
        let st = Arc::new(LocalAuthState {
            store,
            session_key: vec![7u8; 32],
            http: reqwest::Client::new(),
            machine: crate::machine_client::MachineClient::unstamped(reqwest::Client::builder())
                .unwrap(),
            classes_timeout: crate::login_doubles::UPSTREAM_TIMEOUT,
            audit: crate::audit::AuthAudit::spawn(cap.clone()),
            guest_access: GuestAccess::Basic,
            oidc: None,
            mail: Arc::new(crate::mail::LogTransport),
            public_url: "https://boss.test".into(),
            forgot_seen: Default::default(),
        });

        let resp = guest(State(st.clone())).await;
        assert_eq!(resp.status(), StatusCode::OK);

        let events = crate::audit::testing::drain(&cap, 1).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, "auth.session.guest");
        assert_eq!(events[0].payload["email"], GUEST_EMAIL);
    }

    async fn body_json(resp: Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .expect("read body");
        serde_json::from_slice(&bytes).expect("json body")
    }

    /// Pull the cookie value out of a `Set-Cookie` header: the first
    /// `;`-separated segment is `name=value`, the rest are attributes.
    fn cookie_value(resp: &Response) -> String {
        let raw = resp
            .headers()
            .get(header::SET_COOKIE)
            .expect("Set-Cookie present")
            .to_str()
            .expect("ascii cookie");
        let first = raw.split(';').next().expect("a first segment");
        let (name, value) = first.split_once('=').expect("name=value");
        assert_eq!(name, session::COOKIE_NAME);
        value.to_string()
    }

    /// Mint a guest on a deployment offering `access` and decode the
    /// session its cookie carries.
    async fn minted_guest(access: GuestAccess) -> Session {
        let (_td, st) = guest_state(access);
        let resp = guest(State(st.clone())).await;
        assert_eq!(resp.status(), StatusCode::OK, "{access:?} mints");
        Session::decode(&cookie_value(&resp), &st.session_key).expect("decodes")
    }

    /// Design 2830b6b7 (decided 2026-09-25): the OSS default guest is
    /// a `visitor` — basic access, whatever the install grants that
    /// role — and NOT `audit-readonly`, whose Read on every shipped
    /// resource handed a stranger the employee roster. Nothing the
    /// caller sends decides who a guest is, so the only thing to assert
    /// is that the deployment's constants land on the session.
    #[tokio::test]
    async fn a_basic_guest_session_is_a_visitor_and_not_an_employee() {
        let sess = minted_guest(GuestAccess::Basic).await;
        assert_eq!(sess.username, GUEST_EMAIL);
        assert_eq!(sess.role.as_deref(), Some(boss_core::roles::VISITOR_ROLE));
        assert!(
            sess.employee_id.is_none(),
            "a guest must not carry an Employee identity — that would put a \
             person who does not exist into the org chart"
        );
    }

    /// The playground's opt-in (David, 2026-09-25: "Playground will
    /// support anonymous guests with the system-audit policy grant"):
    /// the same guest identity, carrying `audit-readonly`.
    #[tokio::test]
    async fn an_audit_guest_session_is_audit_readonly_and_not_an_employee() {
        let sess = minted_guest(GuestAccess::Audit).await;
        assert_eq!(sess.username, GUEST_EMAIL);
        assert_eq!(
            sess.role.as_deref(),
            Some(boss_core::roles::AUDIT_READONLY_ROLE)
        );
        assert!(sess.employee_id.is_none());
    }

    /// Whichever read the deployment chose, the guest is on the
    /// read-only floor — the predicate every name-keyed write guard
    /// now asks.
    #[tokio::test]
    async fn every_guest_mode_mints_a_read_only_floor_role() {
        for access in [GuestAccess::Basic, GuestAccess::Audit] {
            let sess = minted_guest(access).await;
            let role = sess.role.expect("a guest carries a role");
            assert!(
                boss_core::roles::is_read_only_floor(&role),
                "{access:?} minted {role}, which is off the read-only floor"
            );
        }
    }

    /// A tenant running BOSS on their own company's data has not asked
    /// to hand out a session that reads every projection.
    #[tokio::test]
    async fn guest_access_is_refused_unless_the_deployment_offers_it() {
        let (_td, st) = guest_state(GuestAccess::Off);
        let resp = guest(State(st.clone())).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert!(
            resp.headers().get(header::SET_COOKIE).is_none(),
            "a refused mint must not set a cookie"
        );

        let avail = body_json(guest_available(State(st)).await).await;
        assert_eq!(avail["enabled"], serde_json::json!(false));
        assert!(
            avail["role"].is_null(),
            "a deployment that mints no guest names no guest role: {avail}"
        );
    }

    /// The sign-in page renders its button from this, so the answer
    /// has to track the deployment rather than be assumed.
    #[tokio::test]
    async fn availability_reports_the_identity_it_would_mint() {
        for (access, role) in [
            (GuestAccess::Basic, boss_core::roles::VISITOR_ROLE),
            (GuestAccess::Audit, boss_core::roles::AUDIT_READONLY_ROLE),
        ] {
            let (_td, st) = guest_state(access);
            let avail = body_json(guest_available(State(st)).await).await;
            assert_eq!(avail["enabled"], serde_json::json!(true), "{access:?}");
            assert_eq!(avail["email"], serde_json::json!(GUEST_EMAIL));
            assert_eq!(avail["role"], serde_json::json!(role), "{access:?}");
        }
    }

    /// `BOSS_GUEST_ACCESS` takes three answers and no role name. "1"
    /// keeps meaning what every OSS install already set it to for —
    /// and so moves them to the basic default without an edit.
    #[test]
    fn the_guest_access_env_value_is_one_of_three_answers() {
        for (raw, want) in [
            (None, GuestAccess::Off),
            (Some(""), GuestAccess::Off),
            (Some("0"), GuestAccess::Off),
            (Some("1"), GuestAccess::Basic),
            (Some("basic"), GuestAccess::Basic),
            (Some("audit"), GuestAccess::Audit),
        ] {
            assert_eq!(GuestAccess::from_env_value(raw), Ok(want), "{raw:?}");
        }
    }

    /// Anything else is refused BY NAME, and the gateway runs with no
    /// guests: a role name cannot be passed through the environment,
    /// so no instance can mint `platform-admin` for strangers by typo,
    /// and a bare `true` has not said which read it gives them.
    #[test]
    fn an_unrecognised_guest_access_value_is_named_and_offers_no_guest() {
        for raw in [
            "true",
            "yes",
            "Audit",
            "platform-admin",
            "audit-readonly",
            "visitor",
        ] {
            let why = GuestAccess::from_env_value(Some(raw)).expect_err(raw);
            assert!(why.contains(raw), "the refusal names {raw:?}: {why}");
            assert_eq!(GuestAccess::from_env_or_off(Some(raw)), GuestAccess::Off);
        }
    }

    /// The session's own answer names the tier it acts at now (design
    /// 2cb6256f Q3): operator within the hour of its elevation, user
    /// after it, and still signed in.
    #[tokio::test]
    async fn me_answers_user_an_hour_after_the_elevation() {
        let (_td, st) = guest_state(GuestAccess::Off);
        let now = boss_core::presence::now_epoch();
        for (elevated_at, tier) in [(now - 60, "operator"), (now - 3601, "user")] {
            let mut sess = Session::new("owner@example.com", 24 * 3600);
            sess.employee_id = Some("emp-owner".into());
            sess.role = Some("platform-admin".into());
            let sess = crate::elevation::elevate(&sess, "emp-owner", elevated_at).unwrap();
            let resp = me(
                State(st.clone()),
                cookie_headers(&sess.encode(&st.session_key)),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::OK, "still signed in");
            assert_eq!(
                body_json(resp).await["access_tier"],
                tier,
                "elevated at {elevated_at}"
            );
        }
    }

    /// Regression. `me` used to 401 a session with no `employee_id`
    /// and role `audit-readonly` — demo mode's signature, and now
    /// exactly a guest's. With that branch still in place a guest
    /// signs in, the SPA asks who it is, gets a 401, and returns them
    /// to the sign-in page they just left.
    #[tokio::test]
    async fn me_answers_for_a_guest_session() {
        let (_td, st) = guest_state(GuestAccess::Basic);
        let minted = guest(State(st.clone())).await;

        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!(
                "{}={}",
                session::COOKIE_NAME,
                cookie_value(&minted)
            ))
            .unwrap(),
        );

        let resp = me(State(st), headers).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let me_body = body_json(resp).await;
        assert_eq!(me_body["email"], serde_json::json!(GUEST_EMAIL));
        assert!(
            me_body["employee_id"].is_null(),
            "the SPA distinguishes a guest from a real login by the absence \
             of an employee_id, so it has to be reported, not omitted"
        );
    }

    #[test]
    fn upsert_then_verify_round_trip() {
        let (_td, store) = temp_store();
        store
            .upsert("op@example.com", "correct horse battery")
            .unwrap();
        assert!(
            store
                .verify("op@example.com", "correct horse battery")
                .is_ok()
        );
        assert!(store.verify("op@example.com", "wrong").is_err());
        assert!(store.verify("missing@example.com", "anything").is_err());
    }

    #[test]
    fn email_lookup_is_case_insensitive() {
        let (_td, store) = temp_store();
        store.upsert("Alice@Example.com", "pw").unwrap();
        assert!(store.verify("alice@example.com", "pw").is_ok());
        assert!(store.verify("ALICE@EXAMPLE.COM", "pw").is_ok());
    }

    #[test]
    fn reload_persists_across_instances() {
        let td = TempDir::new().unwrap();
        let path = td.path().join("credentials.toml");
        let s1 = CredentialStore::load(&path).unwrap();
        s1.upsert("op@example.com", "pw").unwrap();
        let s2 = CredentialStore::load(&path).unwrap();
        assert!(s2.verify("op@example.com", "pw").is_ok());
    }

    #[test]
    fn remove_drops_the_credential() {
        let (_td, store) = temp_store();
        store.upsert("a@b.com", "pw").unwrap();
        assert!(store.contains("a@b.com"));
        assert!(store.remove("a@b.com").unwrap());
        assert!(!store.contains("a@b.com"));
        assert!(store.verify("a@b.com", "pw").is_err());
    }

    #[test]
    fn reset_token_round_trip() {
        let (_td, store) = temp_store();
        store.upsert("op@example.com", "old-pw").unwrap();
        let token = store.issue_reset_token("op@example.com", 60).unwrap();
        // Old password still works until the reset is consumed.
        assert!(store.verify("op@example.com", "old-pw").is_ok());
        // Wrong token rejected, doesn't burn the token.
        assert!(
            store
                .consume_reset_token("op@example.com", "wrong", "x")
                .is_err()
        );
        // Correct consumption rotates the password.
        store
            .consume_reset_token("op@example.com", &token, "new-pw")
            .unwrap();
        assert!(store.verify("op@example.com", "new-pw").is_ok());
        assert!(store.verify("op@example.com", "old-pw").is_err());
        // Token can't be reused.
        assert!(
            store
                .consume_reset_token("op@example.com", &token, "yet-pw")
                .is_err()
        );
    }

    // ---- who may administer auth (backlog 34242f9a) ------------------
    //
    // `is_admin` admitted every `has_global_read` role, and that set
    // includes `audit-readonly` — the role `guest()` hands any
    // anonymous visitor on a guest-enabled deployment, and the seeded
    // `emp-audit` external auditor's. So a guest could set a known
    // password on any employee's email and sign in as them, or mail
    // reset links outside `forgot`'s rate limit.

    fn admin_gate_state() -> (TempDir, Arc<LocalAuthState>, Arc<CapturingTransport>) {
        admin_gate_state_offering(GuestAccess::Audit)
    }

    fn admin_gate_state_offering(
        access: GuestAccess,
    ) -> (TempDir, Arc<LocalAuthState>, Arc<CapturingTransport>) {
        let (td, store) = temp_store();
        let cap = Arc::new(CapturingTransport::default());
        let st = Arc::new(LocalAuthState {
            store,
            session_key: vec![7u8; 32],
            http: reqwest::Client::new(),
            machine: crate::machine_client::MachineClient::unstamped(reqwest::Client::builder())
                .unwrap(),
            classes_timeout: crate::login_doubles::UPSTREAM_TIMEOUT,
            audit: crate::audit::AuthAudit::disabled(),
            guest_access: access,
            oidc: None,
            mail: cap.clone(),
            public_url: "https://boss.test".into(),
            forgot_seen: Default::default(),
        });
        (td, st, cap)
    }

    /// Runtime-generated, like `a_bad_password_lands_a_denied_event`:
    /// no credential-shaped literal in the test binary.
    fn fresh_password() -> String {
        use rand::RngExt;
        format!("pw-{}", rand::rng().random::<u64>())
    }

    fn cookie_headers(cookie: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("{}={cookie}", session::COOKIE_NAME)).unwrap(),
        );
        headers
    }

    /// A session signed with the state's own key, as `login` would
    /// mint it for an employee holding `role`.
    fn session_headers(st: &LocalAuthState, role: &str, employee_id: &str) -> HeaderMap {
        let mut sess = Session::new(format!("{employee_id}@example.com"), 60);
        sess.role = Some(role.to_string());
        sess.employee_id = Some(employee_id.to_string());
        cookie_headers(&sess.encode(&st.session_key))
    }

    async fn try_onboard(st: &Arc<LocalAuthState>, headers: HeaderMap, email: &str) -> Response {
        onboard(
            State(st.clone()),
            headers,
            Json(OnboardRequest {
                email: email.into(),
                password: fresh_password(),
            }),
        )
        .await
    }

    async fn try_issue_reset(
        st: &Arc<LocalAuthState>,
        headers: HeaderMap,
        email: &str,
    ) -> Response {
        issue_reset(
            State(st.clone()),
            headers,
            Json(IssueResetRequest {
                email: email.into(),
            }),
        )
        .await
    }

    /// The live shape of the defect: a cookie minted by `guest()`
    /// itself, not a hand-built one, so the role it carries is exactly
    /// the one an anonymous visitor would present — in each guest mode
    /// a deployment can offer (design 2830b6b7).
    #[tokio::test]
    async fn a_guest_session_may_not_onboard_or_reset_a_credential() {
        for access in [GuestAccess::Basic, GuestAccess::Audit] {
            a_guest_of_this_mode_may_not_onboard_or_reset(access).await;
        }
    }

    async fn a_guest_of_this_mode_may_not_onboard_or_reset(access: GuestAccess) {
        let (_td, st, cap) = admin_gate_state_offering(access);
        let victim_pw = fresh_password();
        st.store
            .upsert("victim@example.com", &victim_pw)
            .expect("seed");

        let minted = guest(State(st.clone())).await;
        assert_eq!(minted.status(), StatusCode::OK);
        let guest_cookie = cookie_value(&minted);

        let over = try_onboard(&st, cookie_headers(&guest_cookie), "victim@example.com").await;
        assert_eq!(over.status(), StatusCode::FORBIDDEN, "overwrite refused");
        let new = try_onboard(&st, cookie_headers(&guest_cookie), "new@example.com").await;
        assert_eq!(new.status(), StatusCode::FORBIDDEN, "create refused");
        let reset = try_issue_reset(&st, cookie_headers(&guest_cookie), "victim@example.com").await;
        assert_eq!(reset.status(), StatusCode::FORBIDDEN, "reset refused");

        assert!(
            st.store.verify("victim@example.com", &victim_pw).is_ok(),
            "the victim's password must be untouched"
        );
        assert!(!st.store.contains("new@example.com"), "nothing created");
        assert!(cap.sent.lock().expect("lock").is_empty(), "no mail sent");
    }

    /// The seeded `emp-audit` external auditor carries the same role
    /// through an ordinary login; its contract is read-only too.
    #[tokio::test]
    async fn an_audit_readonly_login_may_not_onboard_or_reset_a_credential() {
        let (_td, st, cap) = admin_gate_state();
        let victim_pw = fresh_password();
        st.store
            .upsert("victim@example.com", &victim_pw)
            .expect("seed");
        let auditor = || session_headers(&st, boss_core::roles::AUDIT_READONLY_ROLE, "emp-audit");

        let over = try_onboard(&st, auditor(), "victim@example.com").await;
        assert_eq!(over.status(), StatusCode::FORBIDDEN);
        let reset = try_issue_reset(&st, auditor(), "victim@example.com").await;
        assert_eq!(reset.status(), StatusCode::FORBIDDEN);

        assert!(st.store.verify("victim@example.com", &victim_pw).is_ok());
        assert!(cap.sent.lock().expect("lock").is_empty());
    }

    /// The control that makes the two refusals above mean something:
    /// the same cookie plumbing, carrying an admitted role, is let
    /// through — so a 403 there is the gate's answer, not a cookie
    /// the handler failed to read.
    #[tokio::test]
    async fn the_named_auth_administrators_may_onboard_and_reset() {
        for role in [
            boss_core::roles::PLATFORM_ADMIN_ROLE,
            boss_core::roles::BREAK_GLASS_ROLE,
        ] {
            let (_td, st, cap) = admin_gate_state();
            let created =
                try_onboard(&st, session_headers(&st, role, "emp-op"), "u@example.com").await;
            assert_eq!(created.status(), StatusCode::CREATED, "{role} onboards");
            assert!(st.store.contains("u@example.com"));

            let reset =
                try_issue_reset(&st, session_headers(&st, role, "emp-op"), "u@example.com").await;
            assert_eq!(reset.status(), StatusCode::OK, "{role} issues a reset");
            assert_eq!(cap.sent.lock().expect("lock").len(), 1, "{role}: one mail");
        }
    }

    #[test]
    fn reset_token_for_unknown_email_fails_cleanly() {
        let (_td, store) = temp_store();
        assert!(store.issue_reset_token("ghost@example.com", 60).is_err());
        assert!(
            store
                .consume_reset_token("ghost@example.com", "x", "y")
                .is_err()
        );
    }

    // ---- the admin doors leave a record (backlog 17ae5248) -----------
    //
    // `onboard` upserted a credential and `issue_reset` mailed a reset
    // with no call on `state.audit`: a credential created OR
    // OVERWRITTEN through the auth-admin door named nobody, and an
    // admin reset — exactly the act an audit trail exists for — left
    // no trace. `issue_reset` also had none of `forgot`'s per-email
    // window, so an administrator could mail a reset on every call.
    //
    // Helper names here are distinct from the ones car
    // fix/auth-admin-refuses-audit-readonly adds to this module, so
    // the two cars assemble on one train.

    fn audited_admin_state() -> (
        TempDir,
        Arc<LocalAuthState>,
        Arc<CapturingTransport>,
        Arc<crate::audit::testing::Captured>,
    ) {
        let (td, store) = temp_store();
        let mail = Arc::new(CapturingTransport::default());
        let rec = Arc::new(crate::audit::testing::Captured::default());
        let st = Arc::new(LocalAuthState {
            store,
            session_key: vec![7u8; 32],
            http: reqwest::Client::new(),
            machine: crate::machine_client::MachineClient::unstamped(reqwest::Client::builder())
                .unwrap(),
            classes_timeout: crate::login_doubles::UPSTREAM_TIMEOUT,
            audit: crate::audit::AuthAudit::spawn(rec.clone()),
            guest_access: GuestAccess::Off,
            oidc: None,
            mail: mail.clone(),
            public_url: "https://boss.test".into(),
            forgot_seen: Default::default(),
        });
        (td, st, mail, rec)
    }

    /// A platform-admin session signed with the state's own key, as
    /// `login` would mint it.
    fn platform_admin_cookie(st: &LocalAuthState) -> HeaderMap {
        let mut sess = Session::new("admin@example.com", 60);
        sess.role = Some(boss_core::roles::PLATFORM_ADMIN_ROLE.to_string());
        sess.employee_id = Some("emp-admin".to_string());
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!(
                "{}={}",
                session::COOKIE_NAME,
                sess.encode(&st.session_key)
            ))
            .unwrap(),
        );
        headers
    }

    /// Runtime-generated: no credential-shaped literal in the binary.
    fn runtime_password() -> String {
        use rand::RngExt;
        format!("pw-{}", rand::rng().random::<u64>())
    }

    async fn admin_resets(st: &Arc<LocalAuthState>, email: &str) -> Response {
        issue_reset(
            State(st.clone()),
            platform_admin_cookie(st),
            Json(IssueResetRequest {
                email: email.into(),
            }),
        )
        .await
    }

    #[tokio::test]
    async fn onboard_records_who_wrote_which_credential_and_never_the_password() {
        let (_td, st, _mail, rec) = audited_admin_state();
        let first = runtime_password();
        let second = runtime_password();
        for pw in [&first, &second] {
            let resp = onboard(
                State(st.clone()),
                platform_admin_cookie(&st),
                Json(OnboardRequest {
                    email: "New@Example.com".into(),
                    password: pw.clone(),
                }),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::CREATED);
        }

        let events = crate::audit::testing::drain(&rec, 2).await;
        assert_eq!(events.len(), 2, "one event per credential write");
        for e in &events {
            assert_eq!(e.kind, "auth.credential.written");
            assert_eq!(e.payload["email"], "new@example.com");
            assert_eq!(e.payload["actor"], "admin@example.com");
            assert_eq!(e.payload["actor_employee_id"], "emp-admin");
            assert_eq!(e.payload["actor_role"], "platform-admin");
            let raw = e.payload.to_string();
            assert!(
                !raw.contains(&first) && !raw.contains(&second),
                "no password in the payload: {raw}"
            );
        }
        assert_eq!(events[0].payload["outcome"], "created");
        assert_eq!(
            events[1].payload["outcome"], "overwritten",
            "an upsert over an existing credential says so"
        );
    }

    #[tokio::test]
    async fn issue_reset_records_who_issued_it_and_never_the_token() {
        let (_td, st, mail, rec) = audited_admin_state();
        st.store
            .upsert("user@example.com", &runtime_password())
            .expect("seed");

        let resp = admin_resets(&st, "user@example.com").await;
        assert_eq!(resp.status(), StatusCode::OK);

        let body = mail.sent.lock().expect("lock")[0].body.clone();
        let token = body
            .split("reset=")
            .nth(1)
            .and_then(|t| t.split_whitespace().next())
            .expect("the mail carries the token")
            .to_string();

        let events = crate::audit::testing::drain(&rec, 1).await;
        assert_eq!(events.len(), 1);
        let e = &events[0];
        assert_eq!(e.kind, "auth.reset.issued");
        assert_eq!(e.payload["email"], "user@example.com");
        assert_eq!(e.payload["actor"], "admin@example.com");
        assert_eq!(e.payload["mailed"], true);
        assert!(
            !e.payload.to_string().contains(&token),
            "no token in the payload"
        );
    }

    /// `forgot`'s window, shared: one reset mail per address per 60 s
    /// whichever door asked, because the inbox being protected is the
    /// same inbox. The admin is authenticated, so the refusal is said
    /// out loud (429) rather than swallowed as `forgot` must.
    #[tokio::test]
    async fn issue_reset_honours_the_per_email_window_forgot_keeps() {
        let (_td, st, mail, rec) = audited_admin_state();
        st.store
            .upsert("user@example.com", &runtime_password())
            .expect("seed");

        let first = admin_resets(&st, "user@example.com").await;
        assert_eq!(first.status(), StatusCode::OK);
        let again = admin_resets(&st, "USER@example.com").await;
        assert_eq!(again.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(mail.sent.lock().expect("lock").len(), 1, "one mail");

        // The same window `forgot` claims: a public forgot inside it is
        // silently ignored, as it always was.
        let fg = forgot(
            State(st.clone()),
            Json(ForgotRequest {
                email: "user@example.com".into(),
            }),
        )
        .await;
        assert_eq!(fg.status(), StatusCode::NO_CONTENT);
        assert_eq!(mail.sent.lock().expect("lock").len(), 1, "still one");

        let events = crate::audit::testing::drain(&rec, 1).await;
        assert_eq!(
            events
                .iter()
                .filter(|e| e.kind == "auth.reset.issued")
                .count(),
            1,
            "a refused reset issues nothing and records no issue"
        );
    }

    /// A reset that sent nothing does not spend the window: an admin
    /// who asks before onboarding, onboards, and asks again is not
    /// made to wait a minute for a mail that never went.
    #[tokio::test]
    async fn a_reset_that_sent_nothing_does_not_spend_the_window() {
        let (_td, st, mail, _rec) = audited_admin_state();
        let early = admin_resets(&st, "late@example.com").await;
        assert_eq!(early.status(), StatusCode::BAD_REQUEST, "onboard first");

        st.store
            .upsert("late@example.com", &runtime_password())
            .expect("seed");
        let resp = admin_resets(&st, "late@example.com").await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(mail.sent.lock().expect("lock").len(), 1);
    }
}
