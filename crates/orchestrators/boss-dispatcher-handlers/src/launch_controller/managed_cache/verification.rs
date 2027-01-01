//! Private managed renewal is an explicit, conserved effect, never a read-only
//! cache check. Native installation/scope/provider use remain unavailable.
use super::{CacheError, ReplacementRefusal};
use async_trait::async_trait;
use base64::Engine;
use boss_jobs::credentials::broker_stage::TrustedKey;
use rsa::signature::Verifier;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(crate) const ISSUER: &str = "https://auth.openai.com";
const CLIENT: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const LIMIT: usize = 256 * 1024;
const RESPONSE_LIMIT: usize = 64 * 1024;

pub(crate) mod recovery;

/// Every original a renewal keeps, in the order it keeps them.
pub(crate) const RENEWAL: [&str; 8] = [
    "original",
    "keys",
    "access-before",
    "refresh-intent",
    "refresh-response",
    "replacement-keys",
    "access-after",
    "replacement",
];

/// Trusted broker installation/lease context, not caller or cached claims.
pub(crate) struct Expected {
    pub run: String,
    pub nonce: uuid::Uuid,
    pub subject: String,
    pub workspace: String,
}

/// What one enrollment operation asked for: terms, not an authority. The
/// broker-owned ledger compares ALL of them with its own original record of
/// the person's consent. It names no subject or workspace on purpose: those
/// are learned from the signed identity, never from whoever asks.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct EnrollmentExpected {
    pub enrollment_operation: uuid::Uuid,
    pub nonce: uuid::Uuid,
    pub credential: String,
    pub approved_email: String,
}
impl EnrollmentExpected {
    fn validate(&self) -> Result<(), CacheError> {
        if self.enrollment_operation.is_nil()
            || self.nonce.is_nil()
            || !nonempty(&self.credential)
            || !nonempty(&self.approved_email)
        {
            return Err(CacheError::InvalidBinding);
        }
        Ok(())
    }
}

/// What may be asked of a provider without spending anything. A recovery is
/// given these alone, so it has no way to repeat a refresh.
#[async_trait]
pub(crate) trait Reads: Send + Sync {
    /// The whole key-set answer, so its original is retained before it is
    /// read for keys.
    async fn keys(&self) -> Result<PrivateResponse, CacheError>;
    async fn userinfo(&self, access: &str) -> Result<PrivateResponse, CacheError>;
}
#[async_trait]
pub(crate) trait Provider: Reads {
    /// Full private response; missing/uncertain replacements never qualify.
    async fn refresh(&self, refresh: &str) -> Result<PrivateResponse, CacheError>;
}

/// Private status/body/EOF originals. Nothing here implements Debug or a public
/// serialization/diagnostic interface; retain() writes only to private storage.
pub(crate) struct PrivateResponse {
    pub status: u16,
    pub body: Vec<u8>,
    pub complete: bool,
}
impl PrivateResponse {
    pub(super) fn original(&self) -> Result<Vec<u8>, CacheError> {
        serde_json::to_vec(&json!({"status":self.status,"complete":self.complete,
            "body_base64":base64::engine::general_purpose::STANDARD.encode(&self.body)}))
        .map_err(|_| CacheError::Unavailable)
    }
    fn object(&self) -> Result<Value, CacheError> {
        if self.status != 200 || !self.complete || self.body.len() > RESPONSE_LIMIT {
            return Err(CacheError::Unavailable);
        }
        serde_json::from_slice(&self.body).map_err(|_| CacheError::Unavailable)
    }
}

/// Private input and originals, shared by renewal and enrollment. It supplies
/// no authority. Every record is durable, exact-read-back, private-only.
#[async_trait]
pub(crate) trait PrivateOriginals: Send {
    async fn input(&mut self) -> Result<Vec<u8>, CacheError>;
    async fn retain(&mut self, phase: &'static str, bytes: &[u8]) -> Result<(), CacheError>;
}
/// A native adapter must attest exact held lease/incarnation/stop/mount BEFORE
/// input is read.
#[async_trait]
pub(crate) trait PrivateRenewal: PrivateOriginals {
    async fn attest(&mut self, expected: &Expected) -> Result<(), CacheError>;
    async fn quarantine(&mut self) -> Result<(), CacheError>;
}
/// A broker-owned enrollment flow must attest the person's consent and its OWN
/// newly produced input BEFORE input is read. No implementation exists outside
/// the tests: the enrollment itself is David's signed act.
#[async_trait]
pub(crate) trait PrivateEnrollment: PrivateOriginals {
    async fn attest_enrollment(&mut self, expected: &EnrollmentExpected) -> Result<(), CacheError>;
}

/// What verified initial consent established. Only `verify_initial_enrollment`
/// constructs it, and it carries no token bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InitialProvenance {
    pub(super) enrollment_operation: uuid::Uuid,
    pub(super) nonce: uuid::Uuid,
    pub(super) approved_email: String,
    pub(super) credential: String,
    pub(super) subject: String,
    pub(super) workspace: String,
}

/// No Debug/Serialize or public bytes accessor: only the private FileStore
/// callback may consume this exact original/replacement binding.
pub(crate) struct Verified {
    run: String,
    nonce: uuid::Uuid,
    original: String,
    replacement: Vec<u8>,
    subject: String,
    /// When the signed id_token these bytes carry expires.
    expires: i64,
    /// Present only on a proof of initial consent, which no lease matches.
    initial: Option<InitialProvenance>,
}
impl super::files::PrivateVerifier for Verified {
    fn verify(&mut self, bytes: &[u8], principal: &str) -> Result<Vec<u8>, CacheError> {
        self.verify_at(bytes, principal, boss_clock_client::wall_now().timestamp())
    }
}
impl Verified {
    /// A proof outlives neither its bytes nor its signed identity.
    fn verify_at(&self, bytes: &[u8], principal: &str, now: i64) -> Result<Vec<u8>, CacheError> {
        let digest = crate::launch_controller::hash(bytes);
        if self.expires <= now
            || principal != self.subject
            || (digest != self.original
                && digest != crate::launch_controller::hash(&self.replacement))
        {
            return Err(CacheError::InvalidBinding);
        }
        Ok(self.replacement.clone())
    }
}
impl Verified {
    pub(super) fn matches(&self, lease: &super::Lease) -> bool {
        self.initial.is_none()
            && self.run == lease.run
            && self.nonce == lease.nonce
            && self.subject == lease.installed.principal
    }
    /// Refuses a renewal's proof: a rotated token is not a person's consent.
    pub(super) fn initial_provenance(&self) -> Result<&InitialProvenance, CacheError> {
        self.initial.as_ref().ok_or(CacheError::InvalidBinding)
    }
    pub(super) fn original_hash(&self) -> &str {
        &self.original
    }
    pub(super) fn replacement(&self) -> &[u8] {
        &self.replacement
    }
}

pub(crate) async fn renew_store<P: Provider>(
    expected: &Expected,
    provider: &P,
    store: super::files::FileStore<super::files::AwaitingVerification>,
    lease: super::Lease,
) -> Result<super::files::FileStore<Verified>, CacheError> {
    let mut ledger = super::files::FileRenewal::new(store, lease);
    let proof = renew(expected, provider, &mut ledger).await?;
    ledger.seal(proof).await
}

/// Fixed provider adapter; no caller-supplied endpoint, issuer, client, proxy,
/// redirect or private diagnostic. Native callers are still uninstalled.
pub(crate) struct OpenAiProvider {
    client: reqwest::Client,
}
enum Operation {
    Keys,
    Userinfo,
    Refresh,
}
impl OpenAiProvider {
    pub(crate) fn new() -> Result<Self, CacheError> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .map_err(|_| CacheError::Unavailable)?;
        Ok(Self { client })
    }
    fn request(
        &self,
        operation: Operation,
        credential: &str,
    ) -> Result<reqwest::Request, CacheError> {
        let request=match operation {
            Operation::Keys=>self.client.get("https://auth.openai.com/.well-known/jwks.json"),
            Operation::Userinfo=>self.client.get("https://auth.openai.com/api/accounts/oauth/userinfo").bearer_auth(credential),
            // Exact pinned0.159.3 native refresh operation, not the different
            // token-sharing registration or a guessed discovery alias.
            Operation::Refresh=>self.client.post("https://auth.openai.com/oauth/token")
                .json(&json!({"client_id":CLIENT,"grant_type":"refresh_token","refresh_token":credential})),
        };
        request
            .header("accept", "application/json")
            .build()
            .map_err(|_| CacheError::Unavailable)
    }
    async fn exchange(
        &self,
        operation: Operation,
        credential: &str,
    ) -> Result<PrivateResponse, CacheError> {
        let mut response = self
            .client
            .execute(self.request(operation, credential)?)
            .await
            .map_err(|_| CacheError::Unavailable)?;
        let status = response.status().as_u16();
        let mut body = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    let take = (RESPONSE_LIMIT + 1)
                        .saturating_sub(body.len())
                        .min(chunk.len());
                    body.extend_from_slice(&chunk[..take]);
                    if body.len() > RESPONSE_LIMIT {
                        return Ok(PrivateResponse {
                            status,
                            body,
                            complete: false,
                        });
                    }
                }
                Ok(None) => {
                    return Ok(PrivateResponse {
                        status,
                        body,
                        complete: true,
                    });
                }
                Err(_) => {
                    return Ok(PrivateResponse {
                        status,
                        body,
                        complete: false,
                    });
                }
            }
        }
    }
}
#[async_trait]
impl Reads for OpenAiProvider {
    async fn keys(&self) -> Result<PrivateResponse, CacheError> {
        self.exchange(Operation::Keys, "").await
    }
    async fn userinfo(&self, access: &str) -> Result<PrivateResponse, CacheError> {
        self.exchange(Operation::Userinfo, access).await
    }
}
#[async_trait]
impl Provider for OpenAiProvider {
    async fn refresh(&self, refresh: &str) -> Result<PrivateResponse, CacheError> {
        self.exchange(Operation::Refresh, refresh).await
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Tokens {
    id_token: String,
    access_token: String,
    refresh_token: String,
    account_id: String,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Cache {
    auth_mode: String,
    #[serde(rename = "OPENAI_API_KEY")]
    api_key: Option<String>,
    tokens: Tokens,
    last_refresh: String,
}
fn nonempty(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= LIMIT
        && value.trim() == value
        && !value.chars().any(char::is_control)
}
fn cache(bytes: &[u8], expected: &Expected) -> Result<Cache, CacheError> {
    let cache = cache_shape(bytes)?;
    if cache.tokens.account_id != expected.workspace {
        return Err(CacheError::InvalidBinding);
    }
    Ok(cache)
}
/// The format alone. Whose cache it is stays unjudged here.
fn cache_shape(bytes: &[u8]) -> Result<Cache, CacheError> {
    if bytes.len() > LIMIT {
        return Err(CacheError::InvalidBinding);
    }
    let cache: Cache = serde_json::from_slice(bytes).map_err(|_| CacheError::InvalidBinding)?;
    if cache.auth_mode != "chatgpt"
        || cache.api_key.is_some()
        || [
            &cache.tokens.id_token,
            &cache.tokens.access_token,
            &cache.tokens.refresh_token,
            &cache.tokens.account_id,
        ]
        .iter()
        .any(|s| !nonempty(s))
        || chrono::DateTime::parse_from_rfc3339(&cache.last_refresh).is_err()
    {
        return Err(CacheError::InvalidBinding);
    }
    Ok(cache)
}

/// What one verified id_token says. Private: no Debug, and the claims never
/// leave this module.
struct SignedIdentity {
    issued: i64,
    expires: i64,
    subject: String,
    workspace: String,
    claims: Value,
}
impl SignedIdentity {
    fn belongs_to(&self, expected: &Expected) -> Result<(), CacheError> {
        if self.subject != expected.subject || self.workspace != expected.workspace {
            return Err(CacheError::InvalidBinding);
        }
        Ok(())
    }
    /// The pinned provider parser's order: the top-level email, otherwise the
    /// signed profile's. A claim of another type is refused, not skipped.
    fn email(&self) -> Result<Option<&str>, CacheError> {
        fn read(value: &Value) -> Result<Option<&str>, CacheError> {
            match value {
                Value::Null => Ok(None),
                Value::String(email) if nonempty(email) => Ok(Some(email)),
                _ => Err(CacheError::InvalidBinding),
            }
        }
        let profile = &self.claims["https://api.openai.com/profile"];
        if !profile.is_null() && !profile.is_object() {
            return Err(CacheError::InvalidBinding);
        }
        let root = read(&self.claims["email"])?;
        let profile = read(&profile["email"])?;
        Ok(root.or(profile))
    }
}
fn identity(
    token: &str,
    keys: &[TrustedKey],
    expected: &Expected,
    now: i64,
) -> Result<SignedIdentity, CacheError> {
    let signed = signed_identity(token, keys, now)?;
    signed.belongs_to(expected)?;
    Ok(signed)
}
/// A signed identity that is current at `now`.
fn signed_identity(
    token: &str,
    keys: &[TrustedKey],
    now: i64,
) -> Result<SignedIdentity, CacheError> {
    let signed = signed_claims(token, keys, now)?;
    if signed.expires <= now {
        return Err(CacheError::InvalidBinding);
    }
    Ok(signed)
}
/// Everything but whether it has expired: who a token named when it was
/// signed. It proves no current sign-in, so only the original of a renewal,
/// whose access token is then presented, may stop here.
fn signed_claims(token: &str, keys: &[TrustedKey], now: i64) -> Result<SignedIdentity, CacheError> {
    let parts = token.split('.').collect::<Vec<_>>();
    let [header, payload, signature] = parts.as_slice() else {
        return Err(CacheError::InvalidBinding);
    };
    let decode = |part: &str| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(part)
            .map_err(|_| CacheError::InvalidBinding)
    };
    let header: Value =
        serde_json::from_slice(&decode(header)?).map_err(|_| CacheError::InvalidBinding)?;
    if header["alg"] != "RS256"
        || ["crit", "jku", "jwk"]
            .iter()
            .any(|key| header.get(key).is_some())
    {
        return Err(CacheError::InvalidBinding);
    }
    let key = keys
        .iter()
        .filter(|key| Some(key.kid.as_str()) == header["kid"].as_str())
        .collect::<Vec<_>>();
    let [key] = key.as_slice() else {
        return Err(CacheError::Unavailable);
    };
    let sig = rsa::pkcs1v15::Signature::try_from(decode(signature)?.as_slice())
        .map_err(|_| CacheError::InvalidBinding)?;
    rsa::pkcs1v15::VerifyingKey::<rsa::sha2::Sha256>::new(key.key.clone())
        .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &sig)
        .map_err(|_| CacheError::InvalidBinding)?;
    let claims: Value =
        serde_json::from_slice(&decode(payload)?).map_err(|_| CacheError::InvalidBinding)?;
    let audience = claims["aud"] == CLIENT || claims["aud"] == json!([CLIENT]);
    let issued = claims["iat"].as_i64().ok_or(CacheError::InvalidBinding)?;
    let expires = claims["exp"].as_i64().ok_or(CacheError::InvalidBinding)?;
    let named = |value: &Value| {
        value
            .as_str()
            .filter(|s| nonempty(s))
            .map(str::to_owned)
            .ok_or(CacheError::InvalidBinding)
    };
    let subject = named(&claims["sub"])?;
    let workspace = named(&claims["https://api.openai.com/auth"]["chatgpt_account_id"])?;
    if claims["iss"] != ISSUER
        || !audience
        || claims.get("azp").is_some_and(|value| value != CLIENT)
        || issued < 0
        || issued > now.saturating_add(5)
        || expires <= issued
        || claims
            .get("nbf")
            .is_some_and(|value| value.as_i64().is_none_or(|n| n > now.saturating_add(5)))
    {
        return Err(CacheError::InvalidBinding);
    }
    Ok(SignedIdentity {
        issued,
        expires,
        subject,
        workspace,
        claims,
    })
}

/// The key set's whole answer is retained before any of it is trusted.
async fn trusted_keys<P: Provider, L: PrivateOriginals>(
    provider: &P,
    ledger: &mut L,
    phase: &'static str,
) -> Result<Vec<TrustedKey>, CacheError> {
    let response = provider.keys().await?;
    ledger.retain(phase, &response.original()?).await?;
    key_set(&response)
}
/// The keys one whole answer names, of which there must be some.
fn key_set(response: &PrivateResponse) -> Result<Vec<TrustedKey>, CacheError> {
    response.object()?;
    let text = std::str::from_utf8(&response.body).map_err(|_| CacheError::Unavailable)?;
    boss_jobs::credentials::broker_stage::parse_key_set(text)
        .filter(|keys| !keys.is_empty())
        .ok_or(CacheError::Unavailable)
}

async fn userinfo<P: Provider, L: PrivateOriginals>(
    provider: &P,
    ledger: &mut L,
    access: &str,
    expected: &Expected,
    phase: &'static str,
) -> Result<(), CacheError> {
    let response = provider.userinfo(access).await?;
    ledger.retain(phase, &response.original()?).await?;
    names_subject(&response, expected)
}
/// The access token this answer was given for belongs to the expected account.
fn names_subject(response: &PrivateResponse, expected: &Expected) -> Result<(), CacheError> {
    if response.object()?["sub"].as_str() != Some(expected.subject.as_str()) {
        return Err(CacheError::InvalidBinding);
    }
    Ok(())
}

/// The record a renewal keeps before its one refresh: which login it is about
/// to spend, by digest, for which run, and when.
fn refresh_intent(
    expected: &Expected,
    began: i64,
    input_sha256: &str,
) -> Result<Vec<u8>, CacheError> {
    serde_json::to_vec(&json!({"run":expected.run,"nonce":expected.nonce,
        "issuer":ISSUER,"client":CLIENT,"operation":"managed-refresh","began":began,
        "input_sha256":input_sha256}))
    .map_err(|_| CacheError::Unavailable)
}

/// Only the signed id_token supplies a verified issuance time. Opaque
/// access/refresh tokens must rotate; access identity is checked through
/// userinfo separately. Keep the exact five-second grace inclusive and
/// expose only fixed refusal codes (34f6b449).
fn replacement_freshness(
    original: &Tokens,
    replacement: &Tokens,
    issued: i64,
    began: i64,
) -> Result<(), CacheError> {
    let cause = if replacement.id_token == original.id_token {
        Some(ReplacementRefusal::IdTokenUnchanged)
    } else if replacement.access_token == original.access_token {
        Some(ReplacementRefusal::AccessTokenUnchanged)
    } else if replacement.refresh_token == original.refresh_token {
        Some(ReplacementRefusal::RefreshTokenUnchanged)
    } else if issued < began.saturating_sub(5) {
        Some(ReplacementRefusal::IdTokenIssuedBeforeRefresh)
    } else {
        None
    };
    match cause {
        Some(cause) => Err(CacheError::StaleReplacement(cause)),
        None => Ok(()),
    }
}

async fn attempt<P: Provider, L: PrivateRenewal>(
    expected: &Expected,
    provider: &P,
    ledger: &mut L,
) -> Result<Verified, CacheError> {
    let input = ledger.input().await?;
    ledger.retain("original", &input).await?;
    let original = cache(&input, expected)?;
    let keys = trusted_keys(provider, ledger, "keys").await?;
    // The Job has stopped, and may have run longer than this token was signed
    // for. Its age proves nothing about the login; the userinfo below does.
    signed_claims(
        &original.tokens.id_token,
        &keys,
        boss_clock_client::wall_now().timestamp(),
    )?
    .belongs_to(expected)?;
    userinfo(
        provider,
        ledger,
        &original.tokens.access_token,
        expected,
        "access-before",
    )
    .await?;
    let began = boss_clock_client::wall_now().timestamp();
    ledger
        .retain(
            "refresh-intent",
            &refresh_intent(expected, began, &crate::launch_controller::hash(&input))?,
        )
        .await?;
    // Only after the durable intent may the rotating effect be attempted.
    let response = provider.refresh(&original.tokens.refresh_token).await?;
    ledger
        .retain("refresh-response", &response.original()?)
        .await?;
    let response = response.object()?;
    let field = |name| {
        response
            .get(name)
            .and_then(Value::as_str)
            .filter(|s| nonempty(s))
            .map(str::to_owned)
            .ok_or(CacheError::InvalidBinding)
    };
    let tokens = Tokens {
        id_token: field("id_token")?,
        access_token: field("access_token")?,
        refresh_token: field("refresh_token")?,
        account_id: expected.workspace.clone(),
    };
    let keys = trusted_keys(provider, ledger, "replacement-keys").await?;
    let signed = identity(
        &tokens.id_token,
        &keys,
        expected,
        boss_clock_client::wall_now().timestamp(),
    )?;
    replacement_freshness(&original.tokens, &tokens, signed.issued, began)?;
    userinfo(
        provider,
        ledger,
        &tokens.access_token,
        expected,
        "access-after",
    )
    .await?;
    let replacement = serde_json::to_vec(&Cache {
        auth_mode: "chatgpt".into(),
        api_key: None,
        tokens,
        last_refresh: boss_clock_client::wall_now().to_rfc3339(),
    })
    .map_err(|_| CacheError::Unavailable)?;
    if replacement.len() > LIMIT {
        return Err(CacheError::InvalidBinding);
    }
    ledger.retain("replacement", &replacement).await?;
    Ok(Verified {
        run: expected.run.clone(),
        nonce: expected.nonce,
        original: crate::launch_controller::hash(&input),
        replacement,
        subject: expected.subject.clone(),
        expires: signed.expires,
        initial: None,
    })
}

pub(crate) async fn renew<P: Provider, L: PrivateRenewal>(
    expected: &Expected,
    provider: &P,
    ledger: &mut L,
) -> Result<Verified, CacheError> {
    // Caller assertions do not let an invalid request read or quarantine a
    // stream. Once attested, every uncertain phase stays unavailable.
    ledger.attest(expected).await?;
    if uuid::Uuid::parse_str(&expected.run)
        .ok()
        .is_none_or(|run| run.is_nil())
        || expected.nonce.is_nil()
        || !nonempty(&expected.subject)
        || !nonempty(&expected.workspace)
    {
        return Err(CacheError::InvalidBinding);
    }
    match attempt(expected, provider, ledger).await {
        Ok(proof) => Ok(proof),
        Err(reason) => {
            let _ = ledger.quarantine().await;
            Err(reason)
        }
    }
}

/// Verify one newly enrolled cache without spending its refresh token. The
/// ledger attests the consent first; the stable subject and workspace are then
/// learned from the signed identity and checked against the access token's own
/// userinfo. The proof installs nothing, grants no lease and makes no stream
/// Ready.
pub(crate) async fn verify_initial_enrollment<P: Provider, L: PrivateEnrollment>(
    enrollment: &EnrollmentExpected,
    provider: &P,
    ledger: &mut L,
) -> Result<Verified, CacheError> {
    enrollment.validate()?;
    ledger.attest_enrollment(enrollment).await?;
    let input = ledger.input().await?;
    ledger.retain("original", &input).await?;
    let enrolled = cache_shape(&input)?;
    let keys = trusted_keys(provider, ledger, "keys").await?;
    let signed = signed_identity(
        &enrolled.tokens.id_token,
        &keys,
        boss_clock_client::wall_now().timestamp(),
    )?;
    if signed.workspace != enrolled.tokens.account_id
        || signed.email()? != Some(enrollment.approved_email.as_str())
    {
        return Err(CacheError::InvalidBinding);
    }
    let expected = Expected {
        run: enrollment.enrollment_operation.to_string(),
        nonce: enrollment.nonce,
        subject: signed.subject,
        workspace: signed.workspace,
    };
    userinfo(
        provider,
        ledger,
        &enrolled.tokens.access_token,
        &expected,
        "access-before",
    )
    .await?;
    Ok(Verified {
        run: expected.run,
        nonce: expected.nonce,
        original: crate::launch_controller::hash(&input),
        replacement: input,
        subject: expected.subject.clone(),
        expires: signed.expires,
        initial: Some(InitialProvenance {
            enrollment_operation: enrollment.enrollment_operation,
            nonce: enrollment.nonce,
            approved_email: enrollment.approved_email.clone(),
            credential: enrollment.credential.clone(),
            subject: expected.subject,
            workspace: expected.workspace,
        }),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use base64::Engine;
    use rsa::signature::{SignatureEncoding, Signer};
    use serde_json::{Value, json};
    use std::sync::Mutex;

    mod recovery;

    const EMAIL: &str = "approved@example.invalid";

    pub(crate) struct FakeProvider {
        key: rsa::RsaPrivateKey,
        keys_status: u16,
        old: String,
        before: String,
        after: String,
        /// None answers the refresh the way a real issuer does: a
        /// replacement minted at the moment of the refresh, recorded in
        /// `minted`. A fixed body is for the refusal cases, never the
        /// qualifying one, because `attempt` judges a replacement's `iat`
        /// against the refresh it answers (backlog 252491a8).
        response: Option<Vec<u8>>,
        minted: Mutex<Option<String>>,
        failed: bool,
        calls: Mutex<Vec<String>>,
    }
    #[async_trait]
    impl Reads for FakeProvider {
        async fn keys(&self) -> Result<PrivateResponse, CacheError> {
            use rsa::traits::PublicKeyParts;
            let key = self.key.to_public_key();
            let enc = |n: &rsa::BigUint| {
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(n.to_bytes_be())
            };
            Ok(PrivateResponse {
                status: self.keys_status,
                complete: true,
                body: serde_json::to_vec(&json!({"keys":[{"kid":"synthetic","kty":"RSA",
                    "alg":"RS256","use":"sig","n":enc(key.n()),"e":enc(key.e())}]}))
                .unwrap(),
            })
        }
        async fn userinfo(&self, access: &str) -> Result<PrivateResponse, CacheError> {
            self.calls.lock().unwrap().push("userinfo".into());
            let subject = match access {
                "SYNTHETIC_OLD_ACCESS" => self.before.clone(),
                "SYNTHETIC_NEW_ACCESS" => self.after.clone(),
                _ => return Err(CacheError::Unavailable),
            };
            Ok(PrivateResponse {
                status: 200,
                complete: true,
                body: serde_json::to_vec(&json!({"sub":subject})).unwrap(),
            })
        }
    }
    #[async_trait]
    impl Provider for FakeProvider {
        async fn refresh(&self, refresh: &str) -> Result<PrivateResponse, CacheError> {
            assert_eq!(refresh, "SYNTHETIC_OLD_REFRESH");
            self.calls.lock().unwrap().push("refresh".into());
            if self.failed {
                return Err(CacheError::Unavailable);
            }
            let body = match &self.response {
                Some(body) => body.clone(),
                None => {
                    let id_token = signed(
                        &self.key,
                        &claims(boss_clock_client::wall_now().timestamp(), "replacement"),
                    );
                    *self.minted.lock().unwrap() = Some(id_token.clone());
                    serde_json::to_vec(&json!({"id_token":id_token,"access_token":"SYNTHETIC_NEW_ACCESS", "refresh_token":"SYNTHETIC_NEW_REFRESH"})).unwrap()
                }
            };
            Ok(PrivateResponse {
                status: 200,
                complete: true,
                body,
            })
        }
    }
    impl FakeProvider {
        /// How often a refresh token was spent on it.
        pub(crate) fn refreshes(&self) -> usize {
            let calls = self.calls.lock().unwrap();
            calls.iter().filter(|call| *call == "refresh").count()
        }
    }
    struct Ledger {
        scope: bool,
        enrollment: EnrollmentExpected,
        bytes: Vec<u8>,
        reads: usize,
        records: Vec<(&'static str, Vec<u8>)>,
        fail: Option<&'static str>,
        quarantined: bool,
    }
    #[async_trait]
    impl PrivateRenewal for Ledger {
        async fn attest(&mut self, _: &Expected) -> Result<(), CacheError> {
            if self.scope {
                Ok(())
            } else {
                Err(CacheError::InvalidBinding)
            }
        }
        async fn quarantine(&mut self) -> Result<(), CacheError> {
            self.quarantined = true;
            Ok(())
        }
    }
    #[async_trait]
    impl PrivateEnrollment for Ledger {
        async fn attest_enrollment(
            &mut self,
            expected: &EnrollmentExpected,
        ) -> Result<(), CacheError> {
            if self.scope && *expected == self.enrollment {
                Ok(())
            } else {
                Err(CacheError::InvalidBinding)
            }
        }
    }
    #[async_trait]
    impl PrivateOriginals for Ledger {
        async fn input(&mut self) -> Result<Vec<u8>, CacheError> {
            self.reads += 1;
            Ok(self.bytes.clone())
        }
        async fn retain(&mut self, phase: &'static str, bytes: &[u8]) -> Result<(), CacheError> {
            // Simulate a durable write that committed before acknowledgment loss.
            self.records.push((phase, bytes.to_vec()));
            if self.fail == Some(phase) {
                Err(CacheError::Unavailable)
            } else {
                Ok(())
            }
        }
    }
    fn signed(key: &rsa::RsaPrivateKey, claims: &Value) -> String {
        let enc = |bytes: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
        let input = format!(
            "{}.{}",
            enc(br#"{"alg":"RS256","kid":"synthetic"}"#),
            enc(&serde_json::to_vec(claims).unwrap())
        );
        let sig =
            rsa::pkcs1v15::SigningKey::<rsa::sha2::Sha256>::new(key.clone()).sign(input.as_bytes());
        format!("{input}.{}", enc(&sig.to_vec()))
    }
    fn claims(now: i64, serial: &str) -> Value {
        json!({"iss":ISSUER,"aud":CLIENT,"sub":"synthetic-subject","email":EMAIL, "iat":now,"exp":now+3600,"jti":serial,
            "https://api.openai.com/auth":{"chatgpt_account_id":"synthetic-workspace"}})
    }
    fn input(id: &str) -> Vec<u8> {
        serde_json::to_vec(&json!({"auth_mode":"chatgpt","OPENAI_API_KEY":null,
            "tokens":{"id_token":id,"access_token":"SYNTHETIC_OLD_ACCESS", "refresh_token":"SYNTHETIC_OLD_REFRESH","account_id":"synthetic-workspace"},
            "last_refresh":"2026-01-01T00:00:00Z"})).unwrap()
    }
    fn fixture() -> (Expected, FakeProvider, Ledger) {
        fixture_signed_by(rsa::RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048).unwrap())
    }
    fn fixture_signed_by(key: rsa::RsaPrivateKey) -> (Expected, FakeProvider, Ledger) {
        let now = boss_clock_client::wall_now().timestamp();
        let old = signed(&key, &claims(now - 30, "original"));
        (
            Expected {
                run: uuid::Uuid::new_v4().to_string(),
                nonce: uuid::Uuid::new_v4(),
                subject: "synthetic-subject".into(),
                workspace: "synthetic-workspace".into(),
            },
            FakeProvider {
                key,
                keys_status: 200,
                old: old.clone(),
                before: "synthetic-subject".into(),
                after: "synthetic-subject".into(),
                response: None,
                minted: Mutex::new(None),
                failed: false,
                calls: Mutex::new(vec![]),
            },
            Ledger {
                scope: true,
                enrollment: EnrollmentExpected {
                    enrollment_operation: uuid::Uuid::new_v4(),
                    nonce: uuid::Uuid::new_v4(),
                    credential: "dedicated-managed-login".into(),
                    approved_email: EMAIL.into(),
                },
                bytes: input(&old),
                reads: 0,
                records: vec![],
                fail: None,
                quarantined: false,
            },
        )
    }
    pub(crate) fn provider_fixture() -> (Expected, FakeProvider, Vec<u8>) {
        let (expected, provider, ledger) = fixture();
        (expected, provider, ledger.bytes)
    }
    /// One synthetic person's enrollment, verified through the production door
    /// each time a proof is asked for. All are signed by one issuer key,
    /// because making a key is the slow part.
    pub(crate) struct Enrolled {
        provider: FakeProvider,
        ledger: Ledger,
    }
    impl Enrolled {
        pub(crate) fn new() -> Self {
            static KEY: std::sync::OnceLock<rsa::RsaPrivateKey> = std::sync::OnceLock::new();
            let key = KEY
                .get_or_init(|| rsa::RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048).unwrap());
            let (_, provider, mut ledger) = fixture_signed_by(key.clone());
            // Its own token, however close in time two people enroll.
            let now = boss_clock_client::wall_now().timestamp();
            let serial = uuid::Uuid::new_v4().to_string();
            ledger.bytes = input(&signed(key, &claims(now - 30, &serial)));
            Self { provider, ledger }
        }
        pub(crate) fn operation(&self) -> uuid::Uuid {
            self.ledger.enrollment.enrollment_operation
        }
        pub(crate) fn login(&self) -> &[u8] {
            &self.ledger.bytes
        }
        pub(crate) async fn proof(&mut self) -> Verified {
            let enrollment = self.ledger.enrollment.clone();
            verify_initial_enrollment(&enrollment, &self.provider, &mut self.ledger)
                .await
                .unwrap()
        }
        /// The same login after a renewal: a rotated token, not a consent.
        pub(crate) async fn renewal(&mut self) -> Verified {
            let (expected, _, _) = fixture_signed_by(self.provider.key.clone());
            renew(&expected, &self.provider, &mut self.ledger)
                .await
                .unwrap()
        }
    }
    impl Enrolled {
        pub(crate) fn provider(&self) -> &FakeProvider {
            &self.provider
        }
        /// The same login renewed through the production door, by the store
        /// that leased it and holds what its run left.
        pub(crate) async fn renew_in(
            &self,
            store: super::super::files::FileStore<super::super::files::AwaitingVerification>,
            lease: super::super::Lease,
        ) -> super::super::files::FileStore<Verified> {
            let expected = Expected {
                run: lease.run.clone(),
                nonce: lease.nonce,
                subject: "synthetic-subject".into(),
                workspace: "synthetic-workspace".into(),
            };
            renew_store(&expected, &self.provider, store, lease)
                .await
                .unwrap()
        }
    }
    /// The cache a Job leaves when it ran past the `exp` of the id_token in it:
    /// signed two hours ago, expired for one.
    pub(crate) fn outlived_fixture() -> (Expected, FakeProvider, Vec<u8>) {
        let (expected, provider, _) = fixture();
        let bytes = input(&signed(&provider.key, &outlived()));
        (expected, provider, bytes)
    }
    fn outlived() -> Value {
        claims(boss_clock_client::wall_now().timestamp() - 7200, "outlived")
    }
    /// The same proof, held until its signed identity has expired.
    pub(crate) fn expire(proof: &mut Verified) {
        proof.expires = boss_clock_client::wall_now().timestamp();
    }

    fn token_markers(id: &str, access: &str, refresh: &str) -> Tokens {
        Tokens {
            id_token: id.into(),
            access_token: access.into(),
            refresh_token: refresh.into(),
            account_id: "synthetic-workspace".into(),
        }
    }

    #[test]
    fn the_replacement_grace_accepts_five_seconds_and_refuses_six() {
        let original = token_markers(
            "SYNTHETIC_OLD_ID",
            "SYNTHETIC_OLD_ACCESS",
            "SYNTHETIC_OLD_REFRESH",
        );
        let replacement = token_markers(
            "SYNTHETIC_NEW_ID",
            "SYNTHETIC_NEW_ACCESS",
            "SYNTHETIC_NEW_REFRESH",
        );
        for issued in [100, 99, 96, 95] {
            assert_eq!(
                replacement_freshness(&original, &replacement, issued, 100),
                Ok(()),
                "issued={issued}"
            );
        }
        for issued in [94, 90, 70] {
            assert_eq!(
                replacement_freshness(&original, &replacement, issued, 100),
                Err(CacheError::StaleReplacement(
                    ReplacementRefusal::IdTokenIssuedBeforeRefresh
                )),
                "issued={issued}"
            );
        }
    }

    #[test]
    fn replacement_refusals_name_each_cause_without_provider_bytes() {
        let original = token_markers(
            "SYNTHETIC_OLD_ID",
            "SYNTHETIC_OLD_ACCESS",
            "SYNTHETIC_OLD_REFRESH",
        );
        for (id, access, refresh, issued, cause, name) in [
            (
                "SYNTHETIC_OLD_ID",
                "SYNTHETIC_NEW_ACCESS",
                "SYNTHETIC_NEW_REFRESH",
                100,
                ReplacementRefusal::IdTokenUnchanged,
                "IdTokenUnchanged",
            ),
            (
                "SYNTHETIC_NEW_ID",
                "SYNTHETIC_OLD_ACCESS",
                "SYNTHETIC_NEW_REFRESH",
                100,
                ReplacementRefusal::AccessTokenUnchanged,
                "AccessTokenUnchanged",
            ),
            (
                "SYNTHETIC_NEW_ID",
                "SYNTHETIC_NEW_ACCESS",
                "SYNTHETIC_OLD_REFRESH",
                100,
                ReplacementRefusal::RefreshTokenUnchanged,
                "RefreshTokenUnchanged",
            ),
            (
                "SYNTHETIC_NEW_ID",
                "SYNTHETIC_NEW_ACCESS",
                "SYNTHETIC_NEW_REFRESH",
                94,
                ReplacementRefusal::IdTokenIssuedBeforeRefresh,
                "IdTokenIssuedBeforeRefresh",
            ),
        ] {
            let replacement = token_markers(id, access, refresh);
            let error = replacement_freshness(&original, &replacement, issued, 100).unwrap_err();
            assert_eq!(error, CacheError::StaleReplacement(cause));
            assert_eq!(format!("{error:?}"), format!("StaleReplacement({name})"));
            let wire = serde_json::to_value(error).unwrap();
            assert_eq!(wire, json!({"StaleReplacement": name}));
            assert_eq!(serde_json::from_value::<CacheError>(wire).unwrap(), error);
        }
    }
    fn no_refresh(provider: &FakeProvider) -> bool {
        !provider.calls.lock().unwrap().contains(&"refresh".into())
    }

    #[tokio::test]
    async fn initial_enrollment_learns_the_account_from_the_signed_identity_without_a_refresh() {
        let (_, provider, mut ledger) = fixture();
        let enrollment = ledger.enrollment.clone();
        let proof = verify_initial_enrollment(&enrollment, &provider, &mut ledger)
            .await
            .unwrap();
        assert_eq!(
            proof.initial_provenance().unwrap(),
            &InitialProvenance {
                enrollment_operation: enrollment.enrollment_operation,
                nonce: enrollment.nonce,
                approved_email: EMAIL.into(),
                credential: enrollment.credential,
                subject: "synthetic-subject".into(),
                workspace: "synthetic-workspace".into(),
            }
        );
        assert_eq!(proof.replacement(), ledger.bytes);
        assert_eq!(*provider.calls.lock().unwrap(), ["userinfo"]);
        assert_eq!(
            ledger.records.iter().map(|r| r.0).collect::<Vec<_>>(),
            ["original", "keys", "access-before"]
        );
        assert!(!ledger.quarantined);
    }

    #[tokio::test]
    async fn initial_verification_refuses_unattested_foreign_and_unretained_inputs() {
        let (_, mut provider, mut ledger) = fixture();
        let attested = ledger.enrollment.clone();
        // Unattested: no consent on record, or any one term it did not name.
        for change in 0..7 {
            let mut asked = attested.clone();
            ledger.scope = change != 0;
            match change {
                0 => (),
                1 => asked.enrollment_operation = uuid::Uuid::new_v4(),
                2 => asked.nonce = uuid::Uuid::new_v4(),
                3 => asked.credential = "another-login".into(),
                4 => asked.approved_email = "other@example.invalid".into(),
                5 => asked.enrollment_operation = uuid::Uuid::nil(),
                _ => asked.approved_email.clear(),
            }
            assert_eq!(
                verify_initial_enrollment(&asked, &provider, &mut ledger)
                    .await
                    .err(),
                Some(CacheError::InvalidBinding),
                "change={change}"
            );
        }
        assert_eq!(ledger.reads, 0, "refused before any private input is read");
        assert!(ledger.records.is_empty());
        assert!(provider.calls.lock().unwrap().is_empty());

        // Unretained: an original whose write is not acknowledged stops there.
        for (phase, calls) in [("original", 0), ("keys", 0), ("access-before", 1)] {
            ledger.fail = Some(phase);
            provider.calls.lock().unwrap().clear();
            assert_eq!(
                verify_initial_enrollment(&attested, &provider, &mut ledger)
                    .await
                    .err(),
                Some(CacheError::Unavailable),
                "phase={phase}"
            );
            assert_eq!(provider.calls.lock().unwrap().len(), calls, "phase={phase}");
        }
        ledger.fail = None;

        // Foreign: the access token answers for another principal.
        provider.before = "foreign-principal".into();
        assert_eq!(
            verify_initial_enrollment(&attested, &provider, &mut ledger)
                .await
                .err(),
            Some(CacheError::InvalidBinding)
        );
        assert!(no_refresh(&provider));
    }

    #[tokio::test]
    async fn initial_enrollment_refuses_a_forged_identity_or_another_workspaces_cache() {
        let (_, provider, mut ledger) = fixture();
        let enrollment = ledger.enrollment.clone();
        let original: Value = serde_json::from_slice(&ledger.bytes).unwrap();
        let foreign_key = rsa::RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048).unwrap();
        let now = boss_clock_client::wall_now().timestamp();
        for (field, value) in [
            ("id_token", json!(signed(&foreign_key, &claims(now, "f")))),
            ("account_id", json!("another-workspace")),
        ] {
            let mut changed = original.clone();
            changed["tokens"][field] = value;
            ledger.bytes = serde_json::to_vec(&changed).unwrap();
            assert_eq!(
                verify_initial_enrollment(&enrollment, &provider, &mut ledger)
                    .await
                    .err(),
                Some(CacheError::InvalidBinding),
                "{field}"
            );
            assert_eq!(
                ledger.records.last().unwrap().0,
                "keys",
                "{field}: refused before the access token is presented"
            );
        }
        assert!(provider.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_approved_email_comes_only_from_the_signed_claims_in_the_pinned_order() {
        let (_, provider, mut ledger) = fixture();
        let enrollment = ledger.enrollment.clone();
        let base = claims(boss_clock_client::wall_now().timestamp(), "email");
        let approved = json!({"email":EMAIL});
        for (root, profile, allowed) in [
            (json!(EMAIL), Value::Null, true),
            (Value::Null, approved.clone(), true),
            (json!("other@example.invalid"), approved.clone(), false),
            (json!(7), approved.clone(), false),
            (json!(""), approved, false),
            (json!(EMAIL), json!({"email":7}), false),
            (Value::Null, json!([EMAIL]), false),
            (Value::Null, Value::Null, false),
        ] {
            let mut changed = base.clone();
            changed["email"] = root.clone();
            changed["https://api.openai.com/profile"] = profile.clone();
            ledger.bytes = input(&signed(&provider.key, &changed));
            assert_eq!(
                verify_initial_enrollment(&enrollment, &provider, &mut ledger)
                    .await
                    .is_ok(),
                allowed,
                "root={root} profile={profile}"
            );
        }
        assert!(no_refresh(&provider));
    }

    /// Only enrollment reads the email claim, so a renewal is not refused, and
    /// its stream not quarantined, over a claim it does not use.
    #[tokio::test]
    async fn a_renewal_does_not_judge_the_email_claim() {
        let (expected, provider, mut ledger) = fixture();
        let mut odd = claims(boss_clock_client::wall_now().timestamp() - 30, "odd");
        odd["email"] = json!(7);
        ledger.bytes = input(&signed(&provider.key, &odd));
        assert_eq!(renew(&expected, &provider, &mut ledger).await.err(), None);
        assert!(!ledger.quarantined);
    }

    #[tokio::test]
    async fn a_refused_key_set_is_retained_whole_before_it_is_refused() {
        let (expected, mut provider, mut ledger) = fixture();
        provider.keys_status = 503;
        assert_eq!(
            renew(&expected, &provider, &mut ledger).await.err(),
            Some(CacheError::Unavailable)
        );
        assert!(ledger.quarantined);
        let (phase, bytes) = ledger.records.last().unwrap();
        assert_eq!(*phase, "keys");
        assert_eq!(
            serde_json::from_slice::<Value>(bytes).unwrap()["status"],
            503
        );
        assert!(provider.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_proof_stops_qualifying_its_bytes_when_the_signed_identity_expires() {
        let (_, provider, mut ledger) = fixture();
        let enrollment = ledger.enrollment.clone();
        let proof = verify_initial_enrollment(&enrollment, &provider, &mut ledger)
            .await
            .unwrap();
        let verify = |now| proof.verify_at(&ledger.bytes, "synthetic-subject", now);
        assert_eq!(verify(proof.expires - 1).unwrap(), ledger.bytes);
        assert_eq!(verify(proof.expires), Err(CacheError::InvalidBinding));
    }

    /// Consent and renewal prove different things, and neither stands in for
    /// the other even when every other field agrees.
    #[tokio::test]
    async fn an_enrollment_proof_matches_no_lease_and_a_renewal_is_not_consent() {
        let (expected, provider, mut ledger) = fixture();
        let lease = |run: &str, nonce| super::super::Lease {
            installed: super::super::Installed {
                credential: "dedicated-managed-login".into(),
                issuer: ISSUER.into(),
                principal: "synthetic-subject".into(),
                generation: "installed-one".into(),
                renewal_owner: "trusted-broker".into(),
            },
            run: run.into(),
            nonce,
            binding: None,
        };
        let renewed = renew(&expected, &provider, &mut ledger).await.unwrap();
        assert!(renewed.matches(&lease(&expected.run, expected.nonce)));
        assert_eq!(
            renewed.initial_provenance(),
            Err(CacheError::InvalidBinding)
        );
        let enrollment = ledger.enrollment.clone();
        let consent = verify_initial_enrollment(&enrollment, &provider, &mut ledger)
            .await
            .unwrap();
        let run = enrollment.enrollment_operation.to_string();
        assert!(!consent.matches(&lease(&run, enrollment.nonce)));
    }

    #[tokio::test]
    async fn a_full_authenticated_replacement_is_retained_before_qualification() {
        let (expected, provider, mut ledger) = fixture();
        let proof = renew(&expected, &provider, &mut ledger).await.unwrap();
        assert_eq!(
            proof.original,
            crate::launch_controller::hash(&ledger.bytes)
        );
        assert_eq!(proof.subject, expected.subject);
        let replaced: Value = serde_json::from_slice(&proof.replacement).unwrap();
        assert_eq!(replaced["tokens"]["refresh_token"], "SYNTHETIC_NEW_REFRESH");
        assert_eq!(
            replaced["tokens"]["id_token"].as_str(),
            provider.minted.lock().unwrap().as_deref()
        );
        assert_eq!(
            ledger.records.iter().map(|r| r.0).collect::<Vec<_>>(),
            [
                "original",
                "keys",
                "access-before",
                "refresh-intent",
                "refresh-response",
                "replacement-keys",
                "access-after",
                "replacement"
            ]
        );
        assert!(!ledger.quarantined);
    }
    /// Backlog 252491a8: gate 7f5e3cfd went red at files.rs:756 with
    /// InvalidBinding because this fixture minted the replacement id_token
    /// when the FIXTURE was built, and a loaded node paused the test for
    /// longer than the 5 s grace `attempt` allows between the refresh
    /// intent and the replacement's `iat`. A real issuer mints at refresh
    /// time, so the fake does too. 6 s is the smallest pause that crosses
    /// the grace whatever the second boundaries (`iat` and `began` are
    /// whole seconds), so this is red on the old fixture every time.
    #[tokio::test]
    async fn a_pause_between_fixture_and_refresh_still_qualifies_a_fresh_replacement() {
        let (expected, provider, mut ledger) = fixture();
        tokio::time::sleep(std::time::Duration::from_secs(6)).await;
        assert_eq!(
            renew(&expected, &provider, &mut ledger).await.err(),
            None,
            "a pause before the refresh is not a refusal"
        );
    }
    #[tokio::test]
    async fn scope_refusal_precedes_every_private_read_or_provider_effect() {
        let (expected, provider, mut ledger) = fixture();
        ledger.scope = false;
        assert!(renew(&expected, &provider, &mut ledger).await.is_err());
        assert_eq!(ledger.reads, 0);
        assert!(provider.calls.lock().unwrap().is_empty());
    }
    #[tokio::test]
    async fn signed_identity_cannot_attest_a_foreign_access_or_refresh_principal() {
        let (expected, mut provider, mut ledger) = fixture();
        provider.before = "foreign-access-subject".into();
        assert!(renew(&expected, &provider, &mut ledger).await.is_err());
        assert!(!provider.calls.lock().unwrap().contains(&"refresh".into()));
        provider.before = expected.subject.clone();
        let mut foreign = claims(boss_clock_client::wall_now().timestamp(), "foreign");
        foreign["sub"] = json!("foreign-refresh-subject");
        let response = serde_json::to_vec(&json!({"id_token":signed(&provider.key,&foreign),"access_token":"SYNTHETIC_NEW_ACCESS", "refresh_token":"SYNTHETIC_NEW_REFRESH"})).unwrap();
        provider.response = Some(response.clone());
        assert!(renew(&expected, &provider, &mut ledger).await.is_err());
        assert!(ledger.quarantined);
        assert!(ledger.records.iter().any(|r| r.0 == "refresh-response"
            && serde_json::from_slice::<Value>(&r.1).unwrap()["body_base64"]
                == base64::engine::general_purpose::STANDARD.encode(&response)));
    }
    #[tokio::test]
    async fn incomplete_or_old_refresh_responses_never_qualify() {
        let (expected, mut provider, mut ledger) = fixture();
        let new = signed(
            &provider.key,
            &claims(boss_clock_client::wall_now().timestamp(), "replacement"),
        );
        for response in [
            json!({}),
            json!({"id_token":provider.old,"access_token":"SYNTHETIC_NEW_ACCESS", "refresh_token":"SYNTHETIC_NEW_REFRESH"}),
            json!({"id_token":new,"access_token":"SYNTHETIC_NEW_ACCESS", "refresh_token":"SYNTHETIC_OLD_REFRESH"}),
        ] {
            provider.response = Some(serde_json::to_vec(&response).unwrap());
            assert!(renew(&expected, &provider, &mut ledger).await.is_err());
            assert!(ledger.quarantined);
        }
    }
    /// Backlog f12a6717: the case above sends the ORIGINAL id_token as its
    /// stale one, so the equality check refuses it first and the 5 s
    /// freshness guard was never the reason anything failed; disabling that
    /// guard left all 61 managed_cache tests green (review of car 50893346).
    /// This replacement is distinct in all three tokens and correctly signed
    /// by the trusted key, so `identity` accepts it (asserted, so the test
    /// names its own cause) and only its `iat`, 60 s before the refresh
    /// intent, can refuse it, after the response is retained and before
    /// the new access token is ever presented.
    #[tokio::test]
    async fn a_distinct_signed_replacement_issued_before_the_refresh_never_qualifies() {
        let (expected, mut provider, mut ledger) = fixture();
        let now = boss_clock_client::wall_now().timestamp();
        let stale = signed(&provider.key, &claims(now - 60, "replacement"));
        assert_ne!(stale, provider.old);
        let keys = trusted_keys(&provider, &mut ledger, "keys").await.unwrap();
        ledger.records.clear();
        assert_eq!(
            identity(&stale, &keys, &expected, now).map(|signed| signed.issued),
            Ok(now - 60),
            "the stale replacement must pass every identity check, or this test pins the wrong refusal"
        );
        provider.response = Some(serde_json::to_vec(&json!({"id_token":stale,"access_token":"SYNTHETIC_NEW_ACCESS", "refresh_token":"SYNTHETIC_NEW_REFRESH"})).unwrap());
        assert_eq!(
            format!(
                "{:?}",
                renew(&expected, &provider, &mut ledger)
                    .await
                    .err()
                    .unwrap()
            ),
            "StaleReplacement(IdTokenIssuedBeforeRefresh)",
            "a verified identity with a stale issuance time must name that cause without token bytes"
        );
        assert!(ledger.quarantined);
        assert_eq!(
            ledger.records.iter().map(|r| r.0).collect::<Vec<_>>(),
            [
                "original",
                "keys",
                "access-before",
                "refresh-intent",
                "refresh-response",
                "replacement-keys"
            ],
            "refused on the replacement's age: retained, never presented"
        );
    }
    #[tokio::test]
    async fn committed_write_error_or_uncertain_refresh_keeps_the_stream_unavailable() {
        let (expected, mut provider, mut ledger) = fixture();
        for phase in [
            "original",
            "refresh-intent",
            "refresh-response",
            "replacement",
        ] {
            ledger.fail = Some(phase);
            assert!(renew(&expected, &provider, &mut ledger).await.is_err());
            assert!(ledger.quarantined);
        }
        ledger.fail = None;
        provider.failed = true;
        assert!(renew(&expected, &provider, &mut ledger).await.is_err());
        assert!(ledger.quarantined);
    }
    #[tokio::test]
    async fn invalid_signed_claims_or_signature_refuse_before_refresh() {
        let (expected, provider, mut ledger) = fixture();
        let base = claims(boss_clock_client::wall_now().timestamp(), "bad");
        for (field, value) in [
            ("iss", json!("https://foreign.invalid")),
            ("aud", json!("foreign-client")),
            ("exp", json!(1)),
            ("sub", json!("foreign-sub")),
            ("iat", json!(4102444800_i64)),
        ] {
            let mut bad = base.clone();
            bad[field] = value;
            ledger.bytes = input(&signed(&provider.key, &bad));
            assert!(renew(&expected, &provider, &mut ledger).await.is_err());
        }
        let foreign = rsa::RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048).unwrap();
        ledger.bytes = input(&signed(&foreign, &base));
        assert!(renew(&expected, &provider, &mut ledger).await.is_err());
        assert!(!provider.calls.lock().unwrap().contains(&"refresh".into()));
    }
    /// Review 96ca2231 F1 (68e53553): the cache is read only after its Job
    /// stopped, so a Job that ran past the id_token it was given leaves an
    /// expired one unless it renewed the login itself. That token names the
    /// account; the access token's own userinfo, and a replacement that must
    /// be current, prove the login still holds.
    #[tokio::test]
    async fn a_login_whose_signed_identity_expired_during_the_job_is_still_renewed() {
        let (expected, provider, bytes) = outlived_fixture();
        let (_, _, mut ledger) = fixture();
        ledger.bytes = bytes;
        let proof = renew(&expected, &provider, &mut ledger).await;
        assert_eq!(proof.as_ref().err(), None);
        assert!(proof.unwrap().expires > boss_clock_client::wall_now().timestamp());
        assert!(!ledger.quarantined);
        assert_eq!(
            *provider.calls.lock().unwrap(),
            ["userinfo", "refresh", "userinfo"]
        );
    }
    /// Only the age is forgiven. Everything else an original had to prove, it
    /// still proves before its refresh token is spent.
    #[tokio::test]
    async fn an_expired_original_still_proves_whose_it_is_before_any_refresh() {
        let (expected, mut provider, bytes) = outlived_fixture();
        let (_, _, mut ledger) = fixture();
        let old = outlived();
        let issued = old["iat"].clone();
        for (field, value) in [
            ("iss", json!("https://foreign.invalid")),
            ("aud", json!("foreign-client")),
            ("azp", json!("foreign-client")),
            ("sub", json!("foreign-sub")),
            (
                "https://api.openai.com/auth",
                json!({"chatgpt_account_id":"foreign-workspace"}),
            ),
            ("exp", issued),
            ("exp", Value::Null),
            ("nbf", json!(4102444800_i64)),
        ] {
            let mut bad = old.clone();
            bad[field] = value;
            ledger.bytes = input(&signed(&provider.key, &bad));
            ledger.quarantined = false;
            assert_eq!(
                renew(&expected, &provider, &mut ledger).await.err(),
                Some(CacheError::InvalidBinding),
                "{bad}"
            );
            assert!(ledger.quarantined, "{bad}");
        }
        let foreign = rsa::RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048).unwrap();
        ledger.bytes = input(&signed(&foreign, &old));
        assert!(renew(&expected, &provider, &mut ledger).await.is_err());
        assert!(
            provider.calls.lock().unwrap().is_empty(),
            "refused before the access token is presented"
        );
        // The access token answers for someone else.
        ledger.bytes = bytes;
        provider.before = "foreign-access-subject".into();
        assert!(renew(&expected, &provider, &mut ledger).await.is_err());
        assert!(no_refresh(&provider));
    }
    /// What comes back must be current: no job ran between its issue and this
    /// read. It is as new as the refresh, so only its `exp` can refuse it.
    #[tokio::test]
    async fn an_expired_replacement_never_qualifies() {
        let (expected, mut provider, mut ledger) = fixture();
        let now = boss_clock_client::wall_now().timestamp();
        let mut spent = claims(now, "replacement");
        spent["iat"] = json!(now - 2);
        spent["exp"] = json!(now - 1);
        provider.response = Some(serde_json::to_vec(&json!({"id_token":signed(&provider.key, &spent),"access_token":"SYNTHETIC_NEW_ACCESS", "refresh_token":"SYNTHETIC_NEW_REFRESH"})).unwrap());
        assert_eq!(
            renew(&expected, &provider, &mut ledger).await.err(),
            Some(CacheError::InvalidBinding)
        );
        assert!(ledger.quarantined);
        assert_eq!(ledger.records.last().unwrap().0, "replacement-keys");
    }
    /// Consent is given now, so an enrollment has no Job to have outlived.
    #[tokio::test]
    async fn an_enrollment_with_an_expired_identity_is_refused() {
        let (_, provider, bytes) = outlived_fixture();
        let (_, _, mut ledger) = fixture();
        ledger.bytes = bytes;
        let enrollment = ledger.enrollment.clone();
        assert_eq!(
            verify_initial_enrollment(&enrollment, &provider, &mut ledger)
                .await
                .err(),
            Some(CacheError::InvalidBinding)
        );
        assert!(provider.calls.lock().unwrap().is_empty());
    }
    #[tokio::test]
    async fn changed_access_after_refresh_and_unbounded_or_ambiguous_bodies_quarantine() {
        let (expected, mut provider, mut ledger) = fixture();
        provider.after = "foreign-new-access".into();
        assert!(renew(&expected, &provider, &mut ledger).await.is_err());
        assert!(ledger.quarantined);
        provider.after = expected.subject.clone();
        for body in [
            b"private non-JSON failure".to_vec(),
            vec![b'x'; RESPONSE_LIMIT + 1],
        ] {
            provider.response = Some(body);
            assert!(renew(&expected, &provider, &mut ledger).await.is_err());
        }
        assert!(ledger.quarantined);
        let incomplete = PrivateResponse {
            status: 200,
            body: br#"{"sub":"synthetic-subject"}"#.to_vec(),
            complete: false,
        };
        assert!(incomplete.object().is_err());
        let rejected = PrivateResponse {
            status: 401,
            body: br#"{"sub":"synthetic-subject"}"#.to_vec(),
            complete: true,
        };
        assert!(rejected.object().is_err());
    }
    #[tokio::test]
    async fn foreign_mode_unknown_fields_and_malformed_cache_refuse_before_provider() {
        let (expected, provider, mut ledger) = fixture();
        let original: Value = serde_json::from_slice(&ledger.bytes).unwrap();
        for (field, value) in [
            ("auth_mode", json!("chatgptAuthTokens")),
            ("OPENAI_API_KEY", json!("SYNTHETIC_OTHER_KEY")),
            ("last_refresh", json!(true)),
            ("unknown", json!("SYNTHETIC_EXTRA")),
        ] {
            let mut cache = original.clone();
            cache[field] = value;
            ledger.bytes = serde_json::to_vec(&cache).unwrap();
            assert!(renew(&expected, &provider, &mut ledger).await.is_err());
        }
        ledger.bytes = b"not a managed cache".to_vec();
        assert!(renew(&expected, &provider, &mut ledger).await.is_err());
        assert!(provider.calls.lock().unwrap().is_empty());
    }
    #[test]
    fn the_native_provider_request_shape_has_fixed_targets_and_private_credentials() {
        let provider = OpenAiProvider::new().unwrap();
        let request = provider
            .request(Operation::Userinfo, "SYNTHETIC_ACCESS")
            .unwrap();
        assert_eq!(
            request.url().as_str(),
            "https://auth.openai.com/api/accounts/oauth/userinfo"
        );
        assert_eq!(
            request.headers()["authorization"],
            "Bearer SYNTHETIC_ACCESS"
        );
        let request = provider
            .request(Operation::Refresh, "SYNTHETIC_REFRESH")
            .unwrap();
        assert_eq!(
            request.url().as_str(),
            "https://auth.openai.com/oauth/token"
        );
        assert_eq!(request.method(), reqwest::Method::POST);
        let body: Value =
            serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(
            body,
            json!({"client_id":CLIENT,"grant_type":"refresh_token","refresh_token":"SYNTHETIC_REFRESH"})
        );
        assert!(request.headers().get("authorization").is_none());
        assert_eq!(
            provider
                .request(Operation::Keys, "")
                .unwrap()
                .url()
                .as_str(),
            "https://auth.openai.com/.well-known/jwks.json"
        );
    }
}
