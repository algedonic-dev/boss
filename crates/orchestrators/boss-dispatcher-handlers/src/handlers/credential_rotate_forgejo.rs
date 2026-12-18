//! `credential.rotate.forgejo` — the credential broker's first
//! rotation handler (packet 7ee101aa, first leg).
//!
//! Rotates a Forgejo access token end-to-end as MACHINE steps of a
//! `rotate-a-credential` packet: mint a replacement via the issuer's
//! admin API, install it into the named k8s Secret its consumers
//! mount, verify by effect (the new token can read the repo it
//! exists for), revoke the old token, and record each phase as the
//! completion of the packet's own `issue` / `install` / `verify` /
//! `revoke` steps — so the audit trail IS the packet, with the rule
//! as actor. THE SECRET VALUE NEVER ENTERS A PACKET — OR AN EVENT:
//! every evidence field records an identifier (token name/id, secret
//! path, value length) or an observed effect, never the value.
//!
//! ## The four rotation events
//!
//! Each phase also lands a domain event at the moment it becomes
//! true — `credential.minted` / `.installed` / `.verified` /
//! `.revoked` — via the registry's rotation door
//! (`POST /api/credentials/{id}/rotation/{phase}`, the census-door
//! precedent: handlers own no database). The maiden rotation left NO
//! events; its provenance existed only as step metadata, findable by
//! archaeology rather than by kind, and a never-emitted kind is
//! invisible to the audit-integrity checker — only design review
//! caught it. The install phase is also what stamps the registry
//! row's `rotated_at`, in the door's own transaction.
//!
//! Emission is guarded so a redelivery after a FINISHED rotation
//! emits nothing (see Idempotence below): `minted` and `installed`
//! fire when the mint/install ran in THIS invocation; the converge
//! path re-emits only `installed` (marked `converged: true`) and only
//! while the packet's `install` step is still unrecorded — a death
//! before the mint event forces a re-mint (the Secret cannot match),
//! so a lost `minted` is structurally impossible. `verified` and
//! `revoked` are gated on their steps the same way. The one residue:
//! a run that died between recording an event and completing its step
//! may re-emit that phase on replay, marked as convergence — an
//! at-least-once trace, never a lost one.
//!
//! Fired by a rule on `step.done.credential-rotation` — a dedicated
//! StepType (the `gate-verdict` precedent) so the rule targets
//! exactly the scope step of a rotation packet and never fires on
//! an ordinary `task`. The rule row carries the credential's
//! consumer declaration as args (which Secret, which user, which
//! scopes, which repo proves it) — per-credential registry data,
//! not code.
//!
//! ## Idempotence (per rotation packet)
//!
//! JetStream is at-least-once, so the whole flow re-runs safely.
//! The minted token's name is derived from the packet id
//! (`rotation_token_name`), which makes the issuer the idempotence
//! ledger:
//!   - name absent            → mint fresh.
//!   - name present AND the installed Secret's last-eight matches
//!     that token → the rotation already happened; converge the
//!     remaining phases (verify / revoke / step evidence) only.
//!   - name present but the Secret does NOT match → a previous
//!     attempt minted and then died before installing; the value is
//!     unrecoverable (Forgejo returns the sha1 exactly once), so
//!     delete the orphan by its ledger id and mint again.
//!
//! Both plans that mint read the credential's registry row first, before
//! the orphan is deleted (backlog f9d686ee): an id the registry does not
//! hold is refused with the forge and the Secret as they were, and a
//! registry that does not answer is retried the same way. A firing that
//! mints nothing does not read it.
//!
//! Order is the protocol: issue, install, verify, THEN revoke — the
//! destructive call runs last and only after the new credential is
//! proven working, exactly as the workflow's own description demands.
//!
//! ## Off-host delivery, and the old token named by its last eight
//!
//! Design 1c90d183 (David, 2026-09-26) adds a credential whose consumer
//! is NOT a mount: the forge host's checkout token, which the host's
//! deposit (`infra/forge/credential-deposit.sh`) takes from the Secret on
//! its next converge pass. The rule declares that as `delivery =
//! "off-host"`, and then "proven working" is not enough to revoke: the
//! old value is still what every consumer on the host reads until the
//! deposit runs. So the scope firing stops after verify, and the host
//! completes the packet's `delivered` step (`credential-delivery`) with
//! the fingerprint of the value it installed; a second rule fires this
//! handler on that step, which re-plans (the Secret already holds this
//! packet's token — a delivery firing never mints), checks the host's
//! fingerprint against the Secret's, and only then revokes. A delivery
//! that names the value by its last eight alone is refused. Every one did
//! until car 97f9697e (2026-12-09), whose writers recorded both names,
//! and none has since 2026-12-12, when the hosts stopped the last eight.
//!
//! The scoper names the old token twice, on the passkey-signed scope step:
//! by `old_token`, its name at the forge, and by `old_token_id`, its numeric
//! id there (design aa8eea32, David 2026-12-14, choice A). A name is not an
//! identity, because the forge may give it to another token once the first
//! is gone; an id alone would let a mistyped digit delete an unrelated
//! token. Both, or neither: one without the other is refused, and so is an
//! id that is not a whole number, before the forge or the Secret is read.
//! That includes every packet admitted under live v11 or before, whose
//! scope step has no id field ([`signed_old_token`]).
//!
//! The pair is judged against the issuer's WHOLE ledger before anything is
//! minted, on every firing after, and on a fresh listing right before the
//! DELETE ([`revoke_target`]): the live row under that id must carry that
//! name. It is refused when the forge lists either half apart from the
//! other, when the token is this rotation's own replacement or one the
//! rule's `spare` declares to another consumer, and, on a firing before
//! this packet's replacement is installed, when neither half is listed
//! (backlog 95dc0521). Neither listed after the install is a token already
//! revoked, so a retry after the DELETE lands its event and its step. A
//! completed `revoke` step ends the rotation: an event redelivered after it
//! reads the packet and nothing else.
//!
//! Nothing else on the packet says which token goes. Both halves are read
//! off the packet's own scope step, never off the event that fired, and
//! only from a step that is completed and `human_only`: the jobs API
//! completes such a step on a passkey ticket bound to its content, and no
//! door writes a completed step. Earlier heads of car 2111f159 resolved the
//! name on every firing, and then saved the id the broker resolved on the
//! packet; its reviews found a reissued name revoked (5ce5f8e6), the save
//! edited (0cef6f4f) and the save made first by someone else (f528ca36).
//! There is no save now, and an `old_token_id` in job metadata is read by
//! nobody.
//!
//! Until 2026-12-13 a scope could name the old token by
//! `old_token_last_eight` instead, the identifier the forge shows its
//! admin beside each token (design 1c90d183 D3). What a person types on a
//! step stays on the record, so the rotate-a-credential row stopped
//! offering it at v11 (published 2026-12-13T14:55Z, with no rotation
//! open), and the broker stopped resolving it: the resolution, the
//! `old_token_resolved` record it left on the packet and its judgement
//! are gone (backlog 0d9a9b86, design c55a1862 D4). A scope that still
//! carries it is refused by [`refuse_retired_scope_naming`], on every
//! firing and before any side effect: ignored, it would let a rotation
//! mint and then revoke nothing while its scoper expects the old token
//! dead.
//!
//! Round 3 of the review of car 85b7b55f (of 3ee1bb0c) found three ways
//! the judgement could be fooled, and each is now closed where it lived:
//!   - F1c: the ledger was one page of fifty. `list_tokens` now reads the
//!     forge's listing to an empty page and refuses a partial one, so every
//!     judgement — the first firing's, the after-DELETE absence — reads
//!     the whole ledger.
//!   - F1d: the DELETE put a string from metadata into the URL path, where
//!     `../../../../repos/david/boss` reached the repository with the
//!     broker's admin root token — and on main the scope step's `old_token`
//!     did the same. The revoke now deletes a LIVE LEDGER ROW by its
//!     numeric id (`revoke_target`), and the issuer port takes nothing
//!     else; a reference no row answers to is simply absent.
//!   - F1e: a last eight shared by two live tokens named whichever the
//!     record said. Closed for good on 2026-12-13: nothing names a token
//!     by its last eight any more.
//!
//! ## Two kinds, one rotation
//!
//! This file is registered under two handler names (backlog 683d7fe9,
//! design c8502e17): `credential.rotate.forgejo`, proved by reading the
//! repository in `verify_repo`, and `credential.rotate.forgejo-registry`
//! for a registry PUSH token (`write:package`), proved by a push the
//! forge's container registry accepts for the image in `verify_image`.
//! The proof is the whole difference ([`Proof`]); everything above and
//! below is shared, so a registry token's revoke is judged by the same
//! code four review rounds hardened.
//!
//! Round 4 (of c4cbc6b5, 2026-09-26) found that "simply absent" was
//! believed on the FIRST firing too: a mistyped `old_token` recorded a
//! revoke while the token the scoper meant stayed live (backlog 95dc0521).
//! Absence is now believed only on a firing that finds this packet's
//! replacement already installed — which only a firing that first found
//! the old token live can have done — and refused, named, before the mint
//! on every other. The same round pinned the after-DELETE absence check
//! and the listing's count to every page (796d8e64), and holds `forge_user`
//! to the forge's username grammar before it enters an admin URL
//! (cd2745b2).
//!
//! What was typed as `old_token` stays on the scope step. A name the ledger
//! holds is written as the ledger row's; text no row answers to may be a
//! pasted value, so every refusal and record names the field instead
//! (backlog f63545d4).

use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext, arg_string};
use boss_jobs::credentials::{RotationPhase, credential_fingerprint};
use serde_json::{Value as JsonValue, json};
use std::sync::Arc;

use super::common::{StepEvent, dispatcher_reader_header};
use super::credential_issuer::{
    ForgeTokenIssuer, SecretStore, TokenInfo, forge_username, registry_image,
};
use super::credential_subject::{judge_event, judge_packet};
use super::credential_verification::{
    VerifyMethod, mark_verified_recorded, verification_event, verified_recorded, verify_fields,
};

// ---------------------------------------------------------------------------
// Pure planning — the decision under test
// ---------------------------------------------------------------------------

/// The minted token's name: `{secret_name}-{first 8 of the packet id}`.
/// The packet id is the rotation's identity, so the name is the
/// idempotence key; the secret-name prefix keeps the issuer's token
/// list legible ("what is this token for" answers itself).
pub fn rotation_token_name(secret_name: &str, job_id: &str) -> String {
    let short: String = job_id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .collect();
    format!("{secret_name}-{short}")
}

/// Last eight characters, the granularity Forgejo's ledger exposes.
pub fn last_eight(s: &str) -> &str {
    let n = s.chars().count();
    if n <= 8 {
        s
    } else {
        let start = s
            .char_indices()
            .nth(n - 8)
            .map(|(i, _)| i)
            .unwrap_or_default();
        &s[start..]
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RotationPlan {
    /// This packet's token exists and the Secret holds it: the
    /// mint+install already happened. Converge the rest only.
    AlreadyInstalled { token_id: i64 },
    /// This packet's token exists but the Secret does not hold it: a
    /// prior attempt lost the value. Delete the orphan (by the id its
    /// ledger row carries), mint again.
    ReplaceStale { orphan_id: i64 },
    /// Nothing from this packet on the issuer yet.
    MintFresh,
}

pub fn plan_rotation(
    existing: &[TokenInfo],
    installed_last8: Option<&str>,
    token_name: &str,
) -> RotationPlan {
    match existing.iter().find(|t| t.name == token_name) {
        None => RotationPlan::MintFresh,
        Some(t) => match installed_last8 {
            Some(l8) if l8 == t.token_last_eight => {
                RotationPlan::AlreadyInstalled { token_id: t.id }
            }
            _ => RotationPlan::ReplaceStale { orphan_id: t.id },
        },
    }
}

/// How the credential reaches its consumers once it is in the Secret —
/// the rule's optional `delivery` arg (design 1c90d183, D1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Consumers read the Secret itself (a mount, `boss credential
    /// pull`): the value is delivered the moment it is installed, so
    /// the revoke follows the verify in the same firing. Today's order,
    /// and the default when the rule says nothing.
    Mount,
    /// A consumer OFF the cluster takes the value from the Secret on
    /// its own schedule — the forge host's deposit, up to one converge
    /// period later. Revoking in that gap breaks every consumer until
    /// the next pass, so the revoke waits for the host to complete the
    /// packet's `delivered` step with the fingerprint of what it installed.
    OffHost,
}

impl Delivery {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mount => "mount",
            Self::OffHost => "off-host",
        }
    }
}

/// The rule's `delivery` arg: absent or `mount` is today's order,
/// `off-host` waits for delivery; anything else is an authoring fault.
fn delivery_arg(args: &[(String, Value)]) -> Result<Delivery, HandlerError> {
    match arg_string(args, "delivery") {
        Err(HandlerError::MissingArg(_)) => Ok(Delivery::Mount),
        Err(e) => Err(e),
        Ok("mount") => Ok(Delivery::Mount),
        Ok("off-host") => Ok(Delivery::OffHost),
        Ok(other) => Err(HandlerError::Permanent(format!(
            "rule arg delivery = {other:?} is neither \"mount\" nor \"off-host\""
        ))),
    }
}

/// The scope step's retired name for the old value, spelled once for
/// every broker (the ratchet in
/// crates/core/boss-testing/tests/no_host_script_names_a_credential_by_its_last_eight.rs
/// holds it to this one line).
const RETIRED_SCOPE_NAMING: &str = "old_token_last_eight";

/// What a scope field says: a null or blank one says nothing.
fn filled<'a>(scope: &'a serde_json::Map<String, JsonValue>, key: &str) -> Option<&'a JsonValue> {
    scope.get(key).filter(|v| match v {
        JsonValue::Null => false,
        JsonValue::String(s) => !s.trim().is_empty(),
        _ => true,
    })
}

/// Refuse a scope that still names the old value by its last eight
/// characters. The rotate-a-credential row stopped offering that field at
/// v11 (published 2026-12-13T14:55Z, with no rotation open), and no broker
/// resolves it any more (backlog 0d9a9b86, design c55a1862 D4). Ignored,
/// it would let a rotation mint and then revoke nothing while its scoper
/// expects the value it named dead, so anything filled in there refuses
/// the firing, before any side effect. The refusal names the field, never
/// what was typed in it (f63545d4); `instead` says what a scope does now.
pub fn refuse_retired_scope_naming(
    scope: &serde_json::Map<String, JsonValue>,
    instead: &str,
) -> Result<(), String> {
    if filled(scope, RETIRED_SCOPE_NAMING).is_none() {
        return Ok(());
    }
    Err(format!(
        "the scope step names the old value by {RETIRED_SCOPE_NAMING}, which the \
         rotate-a-credential row stopped offering at v11 and no broker reads: those \
         characters are part of the secret (backlog 0d9a9b86). This firing mints and \
         revokes nothing; scope a new rotation and {instead}"
    ))
}

/// The scope step's two names for the old token: its name at the forge, and
/// the numeric id the forge gave it.
const OLD_TOKEN: &str = "old_token";
const OLD_TOKEN_ID: &str = "old_token_id";

/// Whether a scope names an old token at all, by either half. The brokers
/// whose issuer gives a token no name and no id refuse one that does.
pub fn names_an_old_token(scope: &serde_json::Map<String, JsonValue>) -> bool {
    filled(scope, OLD_TOKEN).is_some() || names_an_old_token_by_id(scope)
}

/// Whether a scope fills in the old token's numeric id, which only a forge
/// token has.
pub fn names_an_old_token_by_id(scope: &serde_json::Map<String, JsonValue>) -> bool {
    filled(scope, OLD_TOKEN_ID).is_some()
}

/// The old token as the signed scope step names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OldToken<'a> {
    name: &'a str,
    id: i64,
}

/// What ends a packet whose signed scope cannot be acted on: a completed
/// step is not edited, so the next naming is a new rotation's.
const SCOPE_AGAIN: &str = "Set job metadata abandoned = \"true\" to close this packet and open a \
     new rotation whose scope step gives both, or neither to leave the revoke to a person";

/// PURE: which token the scope step names for revocation, or `None` when it
/// names none (a first issue, or a revoke left to a person).
///
/// The scope step is the only place this is read from, and it is believed
/// only as a SIGNED record: completed, so no door writes it again, and
/// `human_only`, so the jobs API completed it on a passkey ticket bound to
/// the fields read here (design aa8eea32). A packet admitted under
/// rotate-a-credential v11 or before could give only the name, and the name
/// alone is never used.
fn signed_old_token(scope: &StepView) -> Result<Option<OldToken<'_>>, String> {
    let (name, id) = (
        filled(&scope.metadata, OLD_TOKEN),
        filled(&scope.metadata, OLD_TOKEN_ID),
    );
    let missing = match (name, id) {
        (None, None) => return Ok(None),
        (Some(_), None) => Some((OLD_TOKEN, OLD_TOKEN_ID)),
        (None, Some(_)) => Some((OLD_TOKEN_ID, OLD_TOKEN)),
        (Some(_), Some(_)) => None,
    };
    if let Some((given, absent)) = missing {
        return Err(format!(
            "the scope step fills in {given} but not {absent}. A token is revoked only when the \
             signed scope names it by both, its name and its numeric id at the forge, because a \
             forge may give a name to a later token; one alone is never used, and a packet opened \
             under rotate-a-credential v11 or before has no {OLD_TOKEN_ID} to give. This firing \
             mints and revokes nothing. {SCOPE_AGAIN}"
        ));
    }
    // Neither half is repeated: what was typed may be a pasted value.
    let digits = id.and_then(JsonValue::as_str).map(str::trim);
    let parsed = digits
        .filter(|d| d.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|d| d.parse::<i64>().ok())
        .filter(|id| *id > 0);
    let (Some(name), Some(id)) = (name.and_then(JsonValue::as_str).map(str::trim), parsed) else {
        return Err(format!(
            "the scope step's {OLD_TOKEN_ID} is not a token's numeric id, a whole number written \
             in digits alone, or its {OLD_TOKEN} is not text; this firing mints and revokes \
             nothing. {SCOPE_AGAIN}"
        ));
    };
    let human_only = JsonValue::Object(scope.metadata.clone());
    if !boss_jobs::human_only::declared(&human_only) {
        return Err(format!(
            "the scope step names an old token but is not {}, so no passkey signed for it; this \
             firing mints and revokes nothing. Open the rotation under the rotate-a-credential \
             protocol, whose scope step a person signs",
            boss_jobs::human_only::KEY
        ));
    }
    Ok(Some(OldToken { name, id }))
}

/// The rule's optional `spare` arg: token names this rotation must never
/// revoke, because another consumer is DECLARED to hold them — an exact
/// name, or a prefix ending in `*` for a broker credential whose
/// instances carry packet-derived suffixes. David, Q2 of design
/// 1c90d183: a leaked token no declared holder matches is revoked; one
/// declared to another consumer is not, and gets its own rotation.
pub fn parse_spare(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn is_spared(name: &str, spare: &[String]) -> bool {
    spare.iter().any(|s| match s.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => name == s,
    })
}

/// May the revoke run now?
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RevokeGate {
    Open,
    /// Off-host and the host has not recorded delivery yet.
    AwaitDelivery,
    /// The host recorded a delivery of something the Secret does not
    /// hold — a stale or foreign value; revoking would strand it.
    Refused(String),
}

pub fn revoke_gate(
    delivery: Delivery,
    delivered_fingerprint: Option<&str>,
    installed_fingerprint: &str,
) -> RevokeGate {
    match (delivery, delivered_fingerprint) {
        (Delivery::Mount, _) => RevokeGate::Open,
        (Delivery::OffHost, None) => RevokeGate::AwaitDelivery,
        (Delivery::OffHost, Some(d)) if d == installed_fingerprint => RevokeGate::Open,
        // A completed step cannot be re-recorded, so this packet cannot
        // finish: the way out is its `abandoned` terminal and a fresh
        // rotation, and the refusal says so rather than leave the reader
        // to derive it. The deposit re-reads the Secret after it finds
        // the packet and records nothing when the value moved under it
        // (review F3), so a mismatch here is not the ordinary race.
        // What the host recorded is not echoed: it is whatever string
        // the completer wrote, and it is already on its own step.
        (Delivery::OffHost, Some(_)) => RevokeGate::Refused(
            "the host recorded delivery of a value whose fingerprint is not that of the \
             value the Secret holds; old token NOT revoked. A completed `delivered` step \
             cannot be recorded again: set job metadata abandoned = \"true\" to close this \
             packet on its `abandoned` terminal, and open a new rotation"
                .to_string(),
        ),
    }
}

// ---------------------------------------------------------------------------
// The handler
// ---------------------------------------------------------------------------

/// What "proven working" means for the token a rule declares — the one
/// thing that differs between the two credential KINDS this file rotates
/// (backlog 683d7fe9, design c8502e17 question image-build). Everything
/// else — the ledger, the naming, the off-host delivery gate, every
/// revoke judgement four review rounds hardened — is one code path, on
/// purpose: a second copy of it would be a second thing to review and a
/// first thing to drift.
///
/// The proof is fixed by the HANDLER a rule names, never by a rule arg:
/// a registry token (`write:package`) cannot read a repository and a
/// repository token cannot push an image, so a rule that could choose
/// its proof could choose one its token passes for the wrong reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proof {
    /// `credential.rotate.forgejo`: the token reads the repository the
    /// rule names in `verify_repo`.
    RepoRead,
    /// `credential.rotate.forgejo-registry`: the forge's container
    /// registry accepts the first act of a push to the image the rule
    /// names in `verify_image`, as `forge_user` with the token.
    RegistryPush,
}

impl Proof {
    fn handler_name(self) -> &'static str {
        match self {
            Self::RepoRead => "credential.rotate.forgejo",
            Self::RegistryPush => "credential.rotate.forgejo-registry",
        }
    }

    /// The rule arg that names what the proof is made against.
    fn target_arg(self) -> &'static str {
        match self {
            Self::RepoRead => "verify_repo",
            Self::RegistryPush => "verify_image",
        }
    }

    /// The `method` the verify step and event record.
    fn method(self) -> VerifyMethod {
        match self {
            Self::RepoRead => VerifyMethod::Api,
            Self::RegistryPush => VerifyMethod::RegistryPush,
        }
    }
}

pub struct CredentialRotateForgejo {
    client: boss_core::machine_token::Client,
    jobs_base: String,
    issuer: Arc<dyn ForgeTokenIssuer>,
    secrets: Arc<dyn SecretStore>,
    proof: Proof,
}

/// One step of the rotation packet as the jobs-api lists it. Its
/// metadata is READ, never written back: a completion merges its own
/// fields through the step merge door (e39a9d2a). The delivery firing
/// reads the scope step's fields and the `delivered` step's evidence
/// from here, because the event that fired it is the delivered step's.
struct StepView {
    id: String,
    status: String,
    metadata: serde_json::Map<String, JsonValue>,
}

/// A non-empty trimmed string field of a step's metadata.
fn meta_str<'a>(m: &'a serde_json::Map<String, JsonValue>, key: &str) -> Option<&'a str> {
    m.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// The token the signed scope names, judged against the issuer's WHOLE
/// ledger as it stands.
///
/// Returns the LIVE ROW to revoke: the one under the signed id, and only
/// while it carries the signed name. `None` is neither half listed, a token
/// already gone; the caller believes that absence only once this packet has
/// installed its replacement, and refuses it on any earlier firing (backlog
/// 95dc0521). One half listed without the other is refused: a name given to
/// a later token, a token renamed, or a mistyped id.
///
/// The revoke deletes that row by its numeric id and by nothing else: a
/// string from the scope step never reaches the forge (round-3 review of
/// car 85b7b55f, F1d — on main the scope step's `old_token` went into the
/// DELETE path as spelled, so `../../../../repos/david/boss` there was a
/// DELETE of the repository, signed with the broker's admin root token).
///
/// Called before any side effect, so a typo costs nothing rather than a
/// minted token that can never finish, and again on a fresh listing right
/// before the DELETE.
fn revoke_target<'a>(
    ledger: &'a [TokenInfo],
    old: OldToken<'_>,
    replacement: &str,
    spare: &[String],
) -> Result<Option<&'a TokenInfo>, String> {
    // By name, before the replacement exists to be listed: the first
    // firing refuses it before the mint.
    if old.name == replacement {
        return Err(format!(
            "the old token is named as {replacement}, this rotation's own replacement"
        ));
    }
    let row = match ledger.iter().find(|t| t.id == old.id) {
        Some(t) if t.name == old.name => t,
        // The names said are the ledger's; what was typed is not repeated.
        listed => {
            let apart = match listed {
                Some(t) => format!(
                    "the forge lists id {} as {}, which is not the name the scope step's \
                     {OLD_TOKEN} gives",
                    t.id, t.name
                ),
                None => match ledger.iter().find(|t| t.name == old.name) {
                    Some(t) => format!(
                        "the forge lists the name the scope step's {OLD_TOKEN} gives under id {}, \
                         not the signed id {}",
                        t.id, old.id
                    ),
                    None => return Ok(None),
                },
            };
            return Err(format!(
                "{apart}. A token is revoked only when it answers to both, so nothing is \
                 revoked, and nothing is minted if this packet has not minted yet. Read the \
                 forge's token list: if id {} is gone and the revoke step is ready, complete that \
                 step by hand naming the id. Otherwise: {SCOPE_AGAIN}",
                old.id
            ));
        }
    };
    if is_spared(&row.name, spare) {
        return Err(format!(
            "old token {} is declared to another consumer (the rule's `spare`); \
             this rotation does not revoke it — rotate that credential first",
            row.name
        ));
    }
    Ok(Some(row))
}

/// The tokens a scoper could have meant, each by both halves of its name:
/// every one [`revoke_target`] would take, the first ten as the forge lists
/// them. A refusal offers these in place of what was typed (backlog
/// f63545d4).
fn names_on_offer(ledger: &[TokenInfo], replacement: &str, spare: &[String]) -> String {
    const MOST: usize = 10;
    let names: Vec<String> = ledger
        .iter()
        .filter(|t| t.name != replacement && !is_spared(&t.name, spare))
        .map(|t| format!("{} (id {})", t.name, t.id))
        .collect();
    match names.len() {
        0 => "none".to_string(),
        n if n > MOST => format!("{} and {} more", names[..MOST].join(", "), n - MOST),
        _ => names.join(", "),
    }
}

impl CredentialRotateForgejo {
    pub fn new(
        jobs_base: impl Into<String>,
        issuer: Arc<dyn ForgeTokenIssuer>,
        secrets: Arc<dyn SecretStore>,
    ) -> Arc<Self> {
        Self::with_proof(jobs_base, issuer, secrets, Proof::RepoRead)
    }

    /// The registry push token's handler,
    /// `credential.rotate.forgejo-registry`: the same rotation, proven by
    /// a push the forge's container registry accepts ([`Proof`]).
    pub fn registry(
        jobs_base: impl Into<String>,
        issuer: Arc<dyn ForgeTokenIssuer>,
        secrets: Arc<dyn SecretStore>,
    ) -> Arc<Self> {
        Self::with_proof(jobs_base, issuer, secrets, Proof::RegistryPush)
    }

    fn with_proof(
        jobs_base: impl Into<String>,
        issuer: Arc<dyn ForgeTokenIssuer>,
        secrets: Arc<dyn SecretStore>,
        proof: Proof,
    ) -> Arc<Self> {
        Arc::new(Self {
            client: super::common::api_client(),
            jobs_base: jobs_base.into(),
            issuer,
            secrets,
            proof,
        })
    }

    fn jobs(&self) -> &str {
        self.jobs_base.trim_end_matches('/')
    }

    /// The packet's steps keyed by spec slug, and its own metadata, of a
    /// packet that is this credential's ([`judge_packet`]). One read
    /// serves every completion below.
    async fn fetch_packet(
        &self,
        job_id: &str,
        credential_id: &str,
    ) -> Result<
        (
            std::collections::HashMap<String, StepView>,
            serde_json::Map<String, JsonValue>,
        ),
        HandlerError,
    > {
        let url = format!("{}/api/jobs/{job_id}", self.jobs());
        let resp = self
            .client
            .get(&url)
            .header("x-boss-user", dispatcher_reader_header())
            .header("x-sim-origin", super::common::sim_origin_value())
            .send()
            .await
            .map_err(|e| HandlerError::Downstream(format!("GET {url}: {e}")))?;
        if !resp.status().is_success() {
            let status = resp.status();
            return Err(HandlerError::Downstream(format!(
                "GET {url} returned {status}"
            )));
        }
        let body: JsonValue = resp
            .json()
            .await
            .map_err(|e| HandlerError::Downstream(format!("{url}: {e}")))?;
        // A body that is not a job is a bad answer, refused before it
        // is judged (backlog 602640e1).
        let body = super::common::row_or_refuse(body, &format!("GET {url}"))
            .map_err(HandlerError::Downstream)?;
        judge_packet(&body, credential_id)?;
        let mut out = std::collections::HashMap::new();
        for s in body
            .get("steps")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
        {
            let (Some(slug), Some(id), Some(status)) = (
                s.get("spec_slug").and_then(|v| v.as_str()),
                s.get("id").and_then(|v| v.as_str()),
                s.get("status").and_then(|v| v.as_str()),
            ) else {
                continue;
            };
            out.insert(
                slug.to_string(),
                StepView {
                    id: id.to_string(),
                    status: status.to_string(),
                    metadata: s
                        .get("metadata")
                        .and_then(|v| v.as_object())
                        .cloned()
                        .unwrap_or_default(),
                },
            );
        }
        let job_meta = body
            .get("metadata")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        Ok((out, job_meta))
    }

    /// Complete one packet step with evidence fields: the fields
    /// through the step merge door, then the status alone
    /// (`common::complete_step`, backlog e39a9d2a) — this merged them
    /// into the step's metadata as read and PUT the whole map back,
    /// which the step PUT refuses once anything wrote the step in
    /// between, and refuses outright in the decided end state.
    /// Already-completed steps are left alone — that is the redelivery
    /// path. A slug the packet lacks is skipped: the packet's workflow
    /// version decides which phases it records.
    async fn complete_step(
        &self,
        rule_name: &str,
        job_id: &str,
        steps: &std::collections::HashMap<String, StepView>,
        slug: &str,
        evidence: &[(&str, String)],
    ) -> Result<(), HandlerError> {
        let Some(step) = steps.get(slug) else {
            tracing::warn!(job_id, slug, "rotation packet has no such step; skipping");
            return Ok(());
        };
        if step.status == "completed" {
            return Ok(());
        }
        let fields = evidence
            .iter()
            .map(|(k, v)| ((*k).to_string(), json!(v)))
            .collect();
        super::common::complete_step(
            &self.client,
            self.jobs(),
            job_id,
            &step.id,
            fields,
            rule_name,
        )
        .await
    }

    /// The credential's registry row must exist before anything is
    /// minted: the rotation door answers 404 for an id it does not hold,
    /// and until backlog f9d686ee that was first met recording the mint,
    /// with a live token already on the forge that nothing declares.
    /// Only the registry's own 404 is absence, and it is permanent. Any
    /// other answer, a 200 that is not this row among them, says nothing
    /// about the row and is retried. `orphan` is the token an earlier
    /// firing of this packet left on the forge, which a refusal names.
    async fn require_registry_row(
        &self,
        credential_id: &str,
        token_name: &str,
        orphan: Option<i64>,
    ) -> Result<(), HandlerError> {
        let url = format!("{}/api/credentials/{credential_id}", self.jobs());
        let resp = self
            .client
            .get(&url)
            .header("x-boss-user", dispatcher_reader_header())
            .header("x-sim-origin", super::common::sim_origin_value())
            .send()
            .await
            .map_err(|e| HandlerError::Downstream(format!("GET {url}: {e}")))?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            let left = orphan.map_or_else(String::new, |id| {
                format!(
                    " An earlier firing of this packet left {token_name} (id {id}) on the forge, \
                     its value lost; it is still there, to be deleted by its id."
                )
            });
            return Err(HandlerError::Permanent(format!(
                "credential {credential_id} has no registry row (GET {url} answered 404): its \
                 rotation events would have nowhere to land, so nothing is minted, installed or \
                 revoked.{left} Declare the row first: a [[credential]] block with this id in \
                 the tenant directory's seeds/credentials.toml, landed by `boss tenant publish`. \
                 This packet's signed scope will not fire again, so publishing the row does not \
                 resume it: set job metadata abandoned = \"true\" to close this packet, then open \
                 a new rotate-a-credential packet"
            )));
        }
        if !status.is_success() {
            return Err(HandlerError::Downstream(format!(
                "GET {url} returned {status}; nothing is minted until the registry answers"
            )));
        }
        let body: JsonValue = resp
            .json()
            .await
            .map_err(|e| HandlerError::Downstream(format!("{url}: {e}")))?;
        let row = super::common::row_or_refuse(body, &format!("GET {url}"))
            .map_err(HandlerError::Downstream)?;
        if row.get("id").and_then(JsonValue::as_str) != Some(credential_id) {
            return Err(HandlerError::Downstream(format!(
                "GET {url} answered some other credential's row; nothing is minted"
            )));
        }
        Ok(())
    }

    /// Land one rotation phase on the log through the registry's
    /// rotation door. The door injects `credential_id` from the path,
    /// records the `credential.<phase>` event, and on the install
    /// phase stamps the row's `rotated_at`. Evidence is identifiers
    /// and observed effects only — never a value.
    async fn record_phase(
        &self,
        rule_name: &str,
        credential_id: &str,
        phase: RotationPhase,
        evidence: JsonValue,
    ) -> Result<(), HandlerError> {
        let url = format!(
            "{}/api/credentials/{credential_id}/rotation/{}",
            self.jobs(),
            phase.as_str()
        );
        super::common::post_json(&self.client, &url, &evidence, rule_name).await
    }
}

#[async_trait]
impl Handler for CredentialRotateForgejo {
    fn name(&self) -> &'static str {
        self.proof.handler_name()
    }

    async fn invoke(
        &self,
        args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let ev = StepEvent::from_payload(&ctx.event_payload)?;

        // The credential's consumer declaration — rule-row data. The forge
        // user enters the admin URL path, so it is judged against the
        // forge's own username grammar here, before any call, and refused
        // permanently: the rule row says the same on every redelivery
        // (backlog cd2745b2). The adapter judges it again where it builds
        // each URL.
        let forge_user =
            forge_username(arg_string(args, "forge_user")?).map_err(HandlerError::Permanent)?;
        let secret_namespace = arg_string(args, "secret_namespace")?;
        let secret_name = arg_string(args, "secret_name")?;
        let secret_key = arg_string(args, "secret_key")?;
        let scopes: Vec<String> = arg_string(args, "scopes")?
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        // What the proof is made against: the repository this handler's
        // kind reads, or the image its kind pushes to ([`Proof`]). The
        // image enters a registry URL path beside the new token, so it is
        // judged here, before any call, and refused permanently — the rule
        // row says the same on every redelivery (the forge_user argument
        // above, for the same reason).
        let verify_target = arg_string(args, self.proof.target_arg())?;
        if self.proof == Proof::RegistryPush {
            registry_image(verify_target).map_err(HandlerError::Permanent)?;
        }
        let delivery = delivery_arg(args)?;
        let spare = match arg_string(args, "spare") {
            Err(HandlerError::MissingArg(_)) => Vec::new(),
            Err(e) => return Err(e),
            Ok(raw) => parse_spare(raw),
        };

        // WHICH STEP FIRED. The scope step (`credential-rotation`)
        // starts a rotation; for an off-host credential the host's
        // `delivered` step (`credential-delivery`) finishes it — the
        // second firing re-plans, finds its token installed, and runs
        // only what is left: the revoke (design 1c90d183, D1).
        let delivery_firing = ev.kind == "credential-delivery";
        if delivery_firing && delivery == Delivery::Mount {
            return Err(HandlerError::Permanent(format!(
                "a `credential-delivery` step fired {}, whose credential is delivered by \
                 mount — there is no delivery to wait for; declare delivery = \"off-host\" \
                 on the rule or remove the step",
                ctx.rule_name
            )));
        }

        // The registry id the rotation events annotate: the packet's
        // Subject, which the rule's own `when` matched. Judged BEFORE any
        // read of a Secret or the ledger. Until backlog fb38a691 the scope
        // step's `credential` was read first, so an edit to that field
        // recorded one credential's mint and revoke as another's.
        let credential_id = ev.subject_id;
        if credential_id.is_empty() {
            return Err(HandlerError::Permanent(
                "rotation packet names no credential: the event carries no subject_id".into(),
            ));
        }
        judge_event(&ev, credential_id)?;

        let token_name = rotation_token_name(secret_name, ev.job_id);

        // One read serves the event-emission guards here AND the step
        // completions at the end. A slug's `completed` status is the
        // recording ledger both share: a phase whose step is recorded
        // had its event recorded first (events land before steps), so
        // a completed step means "already on the log — do not re-emit".
        // The converse does not hold: an open step may sit behind a flip
        // the jobs API refused, so `verified` also reads the packet's own
        // mark (`credential_verification::verified_recorded`, f82a6534).
        let (steps, job_meta) = self.fetch_packet(ev.job_id, credential_id).await?;
        let step_done = |slug: &str| steps.get(slug).is_some_and(|s| s.status == "completed");

        // The revoke is the last phase and lands last, so its completed
        // step is a finished rotation: no redelivery mints, deletes or
        // records again, whatever the ledger lists by now.
        if step_done("revoke") {
            tracing::info!(
                job_id = ev.job_id,
                credential_id,
                "the revoke step is completed: this rotation is finished"
            );
            return Ok(());
        }

        // Which token to revoke, off the packet's own scope step on either
        // firing: the record a person signed, never the event that says it
        // was completed. Judged before the forge or the Secret is read. A
        // scope that names the old token by its last eight is refused here
        // too (backlog 0d9a9b86).
        let scope = steps
            .get("scope")
            .filter(|s| s.status == "completed")
            .ok_or_else(|| {
                HandlerError::Permanent(format!(
                    "packet {} has no completed scope step, so no one has signed for this \
                     rotation; nothing is minted or revoked",
                    ev.job_id
                ))
            })?;
        refuse_retired_scope_naming(
            &scope.metadata,
            "name the old token by old_token and old_token_id",
        )
        .map_err(HandlerError::Permanent)?;
        let old_token = signed_old_token(scope).map_err(HandlerError::Permanent)?;

        // The host's delivery evidence: the fingerprint of the value it
        // installed, read off its own file (identifier, never the value).
        //
        // WHO MAY RECORD IT is, today, whoever the step API admits to
        // complete a step on this packet: `credential-delivery` declares
        // no roles, and the deposit signs with a self-asserted
        // x-boss-user (review F4 of car 85b7b55f). What bounds a forged
        // record is this comparison — a value the Secret does not hold
        // revokes nothing — so its worst cost is a packet that must be
        // abandoned, or (a forger who knew the new fingerprint) the old
        // token revoked up to one converge pass early, which the next
        // deposit repairs because it owes nothing to the forge token.
        // Never a wrong token revoked: the target is the live ledger row
        // under the id and the name the scope step signed for.
        // Binding the record to the host's machine identity is the step
        // API's work, not this handler's.
        let delivered_metadata = if delivery_firing {
            Some(ev.metadata)
        } else {
            steps
                .get("delivered")
                .filter(|s| s.status == "completed")
                .map(|s| &s.metadata)
        };
        let delivered_fingerprint =
            delivered_metadata.and_then(|meta| meta_str(meta, "delivered_fingerprint"));
        // A recorded delivery that names no fingerprint identifies nothing,
        // and a completed step cannot be recorded again: refused on either
        // firing, never waited on.
        if delivered_metadata.is_some() && delivered_fingerprint.is_none() {
            return Err(HandlerError::Permanent(
                "the delivered step carries no usable delivered_fingerprint; nothing is revoked"
                    .into(),
            ));
        }

        // Plan against the issuer's ledger + the installed value.
        let existing = self
            .issuer
            .list_tokens(forge_user)
            .await
            .map_err(HandlerError::Downstream)?;
        let installed = self
            .secrets
            .read_key(secret_namespace, secret_name, secret_key)
            .await
            .map_err(HandlerError::Downstream)?;

        // The installed value's last eight are compared with the ledger in
        // memory and never written (design c55a1862 D4).
        let plan = plan_rotation(&existing, installed.as_deref().map(last_eight), &token_name);

        // The revoke target, judged before anything is minted; the DELETE
        // judges a fresh listing again.
        let live_now = match old_token {
            None => None,
            Some(old) => revoke_target(&existing, old, &token_name, &spare)
                .map_err(HandlerError::Permanent)?,
        };
        // A named old token the ledger does not hold reads as "already
        // revoked" only on a firing AFTER the one that found it live and
        // then minted and installed this packet's replacement — the plan
        // then reads AlreadyInstalled. On any other plan nothing of this
        // packet's has reached the install, and the revoke runs only after
        // it, so nothing of this packet's can have deleted that token: the
        // absence is a typo or a stale reference, and it is refused, by
        // field, before anything is minted (backlog 95dc0521, round-4
        // review of car c4cbc6b5 — until then a mistyped old_token recorded
        // a revoke while the token the scoper meant stayed live).
        if old_token.is_some()
            && live_now.is_none()
            && !matches!(plan, RotationPlan::AlreadyInstalled { .. })
        {
            return Err(HandlerError::Permanent(format!(
                "the scope step names a token by old_token and old_token_id that {forge_user}'s \
                 token ledger does not hold; this packet has not installed its replacement, so \
                 none of its firings can have revoked that token, and nothing is minted or \
                 revoked. Name the old token as the forge lists it (it could be: {}), or, if it \
                 was revoked by hand, rotate without naming one",
                names_on_offer(&existing, &token_name, &spare)
            )));
        }

        if delivery_firing && !matches!(plan, RotationPlan::AlreadyInstalled { .. }) {
            return Err(HandlerError::Permanent(format!(
                "a delivery was recorded on packet {}, but Secret {secret_namespace}/\
                 {secret_name} does not hold its token {token_name}; a delivery firing \
                 never mints, and nothing is revoked",
                ev.job_id
            )));
        }

        // issue + install (or converge if a prior run already did),
        // each phase's event recorded at the moment it becomes true.
        let (token_id, token_value) = match plan {
            RotationPlan::AlreadyInstalled { token_id } => {
                // The Secret provably holds this packet's token; it
                // is the only remaining copy of the value. The mint
                // event cannot be missing (a death before it leaves
                // the Secret unmatched, which re-mints instead of
                // landing here), but a death between the Secret write
                // and the install event loses that record — the step
                // ledger says whether the recording tail ever ran.
                let value = installed.unwrap_or_default();
                if !step_done("install") {
                    self.record_phase(
                        &ctx.rule_name,
                        credential_id,
                        RotationPhase::Installed,
                        json!({
                            "job_id": ev.job_id,
                            "token_name": token_name,
                            "secret_namespace": secret_namespace,
                            "secret_name": secret_name,
                            "secret_key": secret_key,
                            "value_length": value.len(),
                            "converged": true,
                        }),
                    )
                    .await?;
                }
                (token_id, value)
            }
            RotationPlan::ReplaceStale { .. } | RotationPlan::MintFresh => {
                let orphan = match plan {
                    RotationPlan::ReplaceStale { orphan_id } => Some(orphan_id),
                    _ => None,
                };
                let replaced_orphan = orphan.is_some();
                self.require_registry_row(credential_id, &token_name, orphan)
                    .await?;
                if let Some(orphan_id) = orphan {
                    // Orphan from a died attempt; its value is gone
                    // for good, so retire it — by the id its ledger row
                    // carries — before re-minting.
                    self.issuer
                        .delete_token(forge_user, orphan_id)
                        .await
                        .map_err(HandlerError::Downstream)?;
                }
                let minted = self
                    .issuer
                    .create_token(forge_user, &token_name, &scopes)
                    .await
                    .map_err(HandlerError::Downstream)?;
                self.record_phase(
                    &ctx.rule_name,
                    credential_id,
                    RotationPhase::Minted,
                    json!({
                        "job_id": ev.job_id,
                        "token_name": token_name,
                        "token_id": minted.id,
                        "forge_user": forge_user,
                        "scopes": scopes.clone(),
                        "replaced_orphan": replaced_orphan,
                    }),
                )
                .await?;
                self.secrets
                    .write_key(secret_namespace, secret_name, secret_key, &minted.sha1)
                    .await
                    .map_err(HandlerError::Downstream)?;
                self.record_phase(
                    &ctx.rule_name,
                    credential_id,
                    RotationPhase::Installed,
                    json!({
                        "job_id": ev.job_id,
                        "token_name": token_name,
                        "secret_namespace": secret_namespace,
                        "secret_name": secret_name,
                        "secret_key": secret_key,
                        "value_length": minted.sha1.len(),
                    }),
                )
                .await?;
                (minted.id, minted.sha1)
            }
        };

        // Verify by effect BEFORE anything destructive: the new
        // token must actually work at the thing it exists for.
        let proven = match self.proof {
            Proof::RepoRead => {
                self.issuer
                    .repo_readable_with(&token_value, verify_target)
                    .await
            }
            Proof::RegistryPush => {
                self.issuer
                    .registry_push_accepted_with(forge_user, &token_value, verify_target)
                    .await
            }
        }
        .map_err(HandlerError::Downstream)?;
        if !proven {
            return Err(HandlerError::Downstream(match self.proof {
                Proof::RepoRead => format!(
                    "verify-by-effect failed: token {token_name} cannot read {verify_target}; \
                     old token NOT revoked"
                ),
                Proof::RegistryPush => format!(
                    "verify-by-effect failed: the registry refused a push to {verify_target} \
                     as {forge_user} with token {token_name}; old token NOT revoked"
                ),
            }));
        }
        // Keyed on the packet's own mark as well as the step: a flip
        // refused after this point leaves the step open (f82a6534).
        if !verified_recorded(step_done("verify"), &job_meta) {
            self.record_phase(
                &ctx.rule_name,
                credential_id,
                RotationPhase::Verified,
                verification_event(
                    self.proof.method(),
                    json!({
                        "job_id": ev.job_id,
                        "token_name": token_name,
                        (self.proof.target_arg()): verify_target,
                    }),
                ),
            )
            .await?;
            mark_verified_recorded(
                &self.client,
                self.jobs(),
                ev.job_id,
                self.proof.method(),
                &ctx.rule_name,
            )
            .await?;
        }

        // Revoke the old token — last, only what the scoper named, and
        // for an off-host credential only once the host has recorded
        // delivery of exactly the value the Secret holds.
        let mut revoke_evidence: Option<(String, String)> = None;
        let installed_fingerprint = credential_fingerprint(&token_value);
        let gate = revoke_gate(delivery, delivered_fingerprint, &installed_fingerprint);
        if let RevokeGate::Refused(why) = &gate {
            return Err(HandlerError::Permanent(why.clone()));
        }
        let revoke = if gate == RevokeGate::AwaitDelivery {
            tracing::info!(
                job_id = ev.job_id,
                credential_id,
                "off-host delivery: the revoke waits for the host's `delivered` step"
            );
            None
        } else {
            old_token
        };
        if let Some(old) = revoke {
            let old_id = old.id;
            // Judged again against the WHOLE ledger as it stands NOW
            // (`revoke_target`): absent from it here, after this packet's
            // install, is a token already revoked (a retry). What comes
            // back is a LEDGER ROW, deleted by its numeric id and nothing
            // else (round-3 F1d).
            let now = self
                .issuer
                .list_tokens(forge_user)
                .await
                .map_err(HandlerError::Downstream)?;
            let target =
                revoke_target(&now, old, &token_name, &spare).map_err(HandlerError::Permanent)?;
            // What the scope named, for the record: the live row's name
            // when there is one. An absent `old_token` has none, and what
            // was typed is not a name the ledger vouches for, so the record
            // points at the field and gives the signed id.
            let label = target.map(|t| t.name.as_str());
            let named = label.map_or_else(
                || format!("the token the scope step's old_token names (id {old_id})"),
                |name| format!("forgejo token {name} (id {old_id})"),
            );
            let deleted = match target {
                Some(t) => {
                    if t.id == token_id {
                        return Err(HandlerError::Permanent(format!(
                            "old token id {} is this rotation's own replacement",
                            t.id
                        )));
                    }
                    let deleted = self
                        .issuer
                        .delete_token(forge_user, t.id)
                        .await
                        .map_err(HandlerError::Downstream)?;
                    let after = self
                        .issuer
                        .list_tokens(forge_user)
                        .await
                        .map_err(HandlerError::Downstream)?;
                    if after.iter().any(|a| a.id == t.id) {
                        return Err(HandlerError::Downstream(format!(
                            "old token {} (id {}) still present after delete",
                            t.name, t.id
                        )));
                    }
                    deleted
                }
                None => false,
            };
            let confirmed_dead =
                format!("issuer token list for {forge_user} no longer contains {named}");
            // The event records the confirmed absence, whichever run
            // performed the deletion — `deleted_now` says which kind
            // of observation this record is. Tokens are named by name, id
            // and fingerprint, never by their last eight (backlog 0d9a9b86,
            // design c55a1862). `old_token_named_by` is always `old_token`
            // since 2026-12-13; events before it may say a last eight did.
            //
            // The fingerprint here is the INSTALLED value's, hashed by the
            // broker from the Secret, and `delivery_witness` names the key
            // of the host's attestation that it holds that value, checked
            // equal above. Events before 2026-12-12 may name the legacy
            // `delivered_last_eight` there: only a suffix matched, which is
            // weaker evidence (review b300cd49 F2, car b664c4d9).
            let off_host = matches!(delivery, Delivery::OffHost);
            let installed_fingerprint = off_host.then_some(&installed_fingerprint);
            let delivery_witness = off_host.then_some("delivered_fingerprint");
            self.record_phase(
                &ctx.rule_name,
                credential_id,
                RotationPhase::Revoked,
                json!({
                    "job_id": ev.job_id,
                    "old_token": label,
                    "old_token_id": old_id,
                    "old_token_named_by": "old_token",
                    "delivery": delivery.as_str(),
                    "installed_fingerprint": installed_fingerprint,
                    "delivery_witness": delivery_witness,
                    "deleted_now": deleted,
                    "confirmed_dead": confirmed_dead,
                }),
            )
            .await?;
            revoke_evidence = Some((
                if deleted {
                    format!("{named} deleted via admin API")
                } else {
                    format!("{named} was already absent")
                },
                confirmed_dead,
            ));
        }

        // Record each phase as the packet's own steps (fetched once,
        // above — the same read the emission guards used). The step
        // PUTs carry the human-facing evidence: actor = this rule,
        // identifiers and observed effects, never a value.
        self.complete_step(
            &ctx.rule_name,
            ev.job_id,
            &steps,
            "issue",
            &[
                (
                    "issued",
                    format!(
                        "forgejo token {token_name} (id {token_id}) minted via \
                         POST /api/v1/admin/users/{forge_user}/tokens"
                    ),
                ),
                (
                    "issuer",
                    format!(
                        "credential-broker ({}), root credential boss-credential-broker-root",
                        ctx.rule_name
                    ),
                ),
            ],
        )
        .await?;
        self.complete_step(
            &ctx.rule_name,
            ev.job_id,
            &steps,
            "install",
            &[
                (
                    "installed",
                    format!(
                        "k8s Secret {secret_namespace}/{secret_name} key {secret_key} \
                         updated ({} bytes); {}",
                        token_value.len(),
                        match delivery {
                            Delivery::Mount => "consumers pick it up from their mounts",
                            Delivery::OffHost =>
                                "the host's deposit takes it on its next pass and records \
                                 delivery on this packet; the revoke waits for that",
                        }
                    ),
                ),
                ("permissions", scopes.join(",")),
                // What the protocol's `delivered` step gates on.
                ("delivery", delivery.as_str().to_string()),
            ],
        )
        .await?;
        self.complete_step(
            &ctx.rule_name,
            ev.job_id,
            &steps,
            "verify",
            &verify_fields(
                match self.proof {
                    Proof::RepoRead => format!(
                        "GET /api/v1/repos/{verify_target} authenticated with the new token"
                    ),
                    Proof::RegistryPush => format!(
                        "POST /v2/{verify_target}/blobs/uploads/ as {forge_user} with the \
                         new token: the registry opened a push session (202), cancelled unused"
                    ),
                },
                self.proof.method(),
            ),
        )
        .await?;
        if let Some((revoked, confirmed_dead)) = revoke_evidence {
            self.complete_step(
                &ctx.rule_name,
                ev.job_id,
                &steps,
                "revoke",
                &[("revoked", revoked), ("confirmed_dead", confirmed_dead)],
            )
            .await?;
        } else if gate == RevokeGate::Open {
            tracing::info!(
                job_id = ev.job_id,
                "no old_token named on the scope step; revoke left to its assignee"
            );
        }

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::credential_issuer::MintedToken;
    use crate::handlers::credential_subject::stub::{
        About, ELSEWHERE, PASTED, assert_unechoed, steerings,
    };
    use std::collections::HashMap;
    use std::sync::Mutex;

    // ----- pure planning -----

    #[test]
    fn token_name_derives_from_secret_and_packet_id() {
        assert_eq!(
            rotation_token_name("boss-dev-forge-token", "7ee101aa-3267-4745"),
            "boss-dev-forge-token-7ee101aa"
        );
    }

    #[test]
    fn last_eight_handles_short_and_long() {
        assert_eq!(last_eight("abc"), "abc");
        assert_eq!(last_eight("0123456789abcdef"), "89abcdef");
    }

    fn tok(id: i64, name: &str, last8: &str) -> TokenInfo {
        TokenInfo {
            id,
            name: name.into(),
            token_last_eight: last8.into(),
        }
    }

    #[test]
    fn plan_mints_fresh_when_issuer_has_no_rotation_token() {
        let plan = plan_rotation(&[tok(1, "other", "aaaa1111")], None, "sec-7ee101aa");
        assert_eq!(plan, RotationPlan::MintFresh);
    }

    #[test]
    fn plan_recognizes_a_completed_install() {
        let plan = plan_rotation(
            &[tok(9, "sec-7ee101aa", "89abcdef")],
            Some("89abcdef"),
            "sec-7ee101aa",
        );
        assert_eq!(plan, RotationPlan::AlreadyInstalled { token_id: 9 });
    }

    #[test]
    fn plan_replaces_an_orphan_whose_value_was_lost() {
        // Token minted, process died before the Secret write: the
        // installed value (or its absence) does not match.
        let existing = [tok(9, "sec-7ee101aa", "89abcdef")];
        assert_eq!(
            plan_rotation(&existing, Some("00000000"), "sec-7ee101aa"),
            RotationPlan::ReplaceStale { orphan_id: 9 }
        );
        assert_eq!(
            plan_rotation(&existing, None, "sec-7ee101aa"),
            RotationPlan::ReplaceStale { orphan_id: 9 }
        );
    }

    // ----- in-memory fakes -----

    #[derive(Default)]
    struct FakeIssuer {
        tokens: Mutex<Vec<TokenInfo>>,
        /// sha1 by token name, so verification can check "the minted
        /// value authenticates".
        values: Mutex<HashMap<String, String>>,
        minted: Mutex<Vec<(String, Vec<String>)>>,
        next_id: Mutex<i64>,
        /// Every proof asked, in order: `repo <repo>` or
        /// `push <image> as <user>`.
        proofs: Mutex<Vec<String>>,
        /// The registry refuses every push (a token without the scope).
        registry_refuses: Mutex<bool>,
        /// The value the next mint returns, when a test needs one with no
        /// coincidental overlap with the records it searches; else the
        /// readable `sha1-of-<name>-<id>`.
        next_value: Mutex<Option<String>>,
        /// Every id a DELETE named, in order, whether or not it was listed.
        deleted: Mutex<Vec<i64>>,
    }

    impl FakeIssuer {
        fn with_tokens(tokens: Vec<TokenInfo>) -> Arc<Self> {
            let f = Self::default();
            *f.tokens.lock().unwrap() = tokens;
            *f.next_id.lock().unwrap() = 100;
            Arc::new(f)
        }
    }

    #[async_trait]
    impl ForgeTokenIssuer for FakeIssuer {
        async fn list_tokens(&self, _user: &str) -> Result<Vec<TokenInfo>, String> {
            Ok(self.tokens.lock().unwrap().clone())
        }
        async fn create_token(
            &self,
            _user: &str,
            name: &str,
            scopes: &[String],
        ) -> Result<MintedToken, String> {
            let mut id = self.next_id.lock().unwrap();
            *id += 1;
            let sha1 = self
                .next_value
                .lock()
                .unwrap()
                .take()
                .unwrap_or_else(|| format!("sha1-of-{name}-{}", *id));
            self.tokens.lock().unwrap().push(TokenInfo {
                id: *id,
                name: name.to_string(),
                token_last_eight: last_eight(&sha1).to_string(),
            });
            self.values
                .lock()
                .unwrap()
                .insert(name.to_string(), sha1.clone());
            self.minted
                .lock()
                .unwrap()
                .push((name.to_string(), scopes.to_vec()));
            Ok(MintedToken { id: *id, sha1 })
        }
        async fn delete_token(&self, _user: &str, token_id: i64) -> Result<bool, String> {
            self.deleted.lock().unwrap().push(token_id);
            let mut toks = self.tokens.lock().unwrap();
            let before = toks.len();
            toks.retain(|t| t.id != token_id);
            Ok(toks.len() < before)
        }
        async fn repo_readable_with(&self, token: &str, repo: &str) -> Result<bool, String> {
            self.proofs.lock().unwrap().push(format!("repo {repo}"));
            Ok(self.values.lock().unwrap().values().any(|v| v == token))
        }
        async fn registry_push_accepted_with(
            &self,
            user: &str,
            token: &str,
            image: &str,
        ) -> Result<bool, String> {
            self.proofs
                .lock()
                .unwrap()
                .push(format!("push {image} as {user}"));
            Ok(!*self.registry_refuses.lock().unwrap()
                && self.values.lock().unwrap().values().any(|v| v == token))
        }
    }

    #[derive(Default)]
    struct FakeSecrets {
        map: Mutex<HashMap<String, String>>,
    }

    impl FakeSecrets {
        fn seeded(ns: &str, name: &str, key: &str, value: &str) -> Arc<Self> {
            let f = Self::default();
            f.map
                .lock()
                .unwrap()
                .insert(format!("{ns}/{name}/{key}"), value.to_string());
            Arc::new(f)
        }
        fn get(&self, ns: &str, name: &str, key: &str) -> Option<String> {
            self.map
                .lock()
                .unwrap()
                .get(&format!("{ns}/{name}/{key}"))
                .cloned()
        }
    }

    #[async_trait]
    impl SecretStore for FakeSecrets {
        async fn read_key(
            &self,
            ns: &str,
            name: &str,
            key: &str,
        ) -> Result<Option<String>, String> {
            Ok(self.get(ns, name, key))
        }
        async fn write_key(
            &self,
            ns: &str,
            name: &str,
            key: &str,
            value: &str,
        ) -> Result<(), String> {
            self.map
                .lock()
                .unwrap()
                .insert(format!("{ns}/{name}/{key}"), value.to_string());
            Ok(())
        }
    }

    // ----- jobs-api stub (the house axum idiom) -----

    type Captured = std::sync::Arc<Mutex<Vec<(String, JsonValue)>>>;

    /// A rotation packet with the machine phases pending. Returns the
    /// stub's base URL + captured step PUTs as (step_id, body) +
    /// captured rotation-door POSTs as ("{credential_id}/{phase}", body).
    async fn stub_jobs_api(
        step_statuses: &'static [(&'static str, &'static str)],
    ) -> (String, Captured, Captured) {
        stub_jobs_api_with(
            step_statuses
                .iter()
                .map(|(slug, status)| (*slug, *status, json!({ "kept": "yes" })))
                .collect(),
        )
        .await
    }

    /// The same stub, each step carrying the metadata the test names —
    /// what the delivery trigger reads the scope step's fields from.
    async fn stub_jobs_api_with(
        step_rows: Vec<(&'static str, &'static str, JsonValue)>,
    ) -> (String, Captured, Captured) {
        let api = stub_api(step_rows).await;
        (api.url, api.captured, api.rotations)
    }

    /// A STATEFUL jobs API: a completion flips the step it names and a
    /// merge lands its keys, so a second firing reads what the first one
    /// wrote — the only way a retry or a redelivery is tested as the
    /// broker meets it. `fail_once` names writes the API refuses 503
    /// exactly once (`<credential>/<phase>` at the rotation door,
    /// `step-<slug>` for a step's status PUT, `job/metadata` at the job
    /// merge door): the jobs-API blip the
    /// review of car 85b7b55f (F1) put between the forge DELETE and its
    /// record.
    struct StubApi {
        url: String,
        captured: Captured,
        rotations: Captured,
        job_patches: Captured,
        job_meta: Arc<Mutex<serde_json::Map<String, JsonValue>>>,
        steps: Arc<Mutex<Vec<(String, String, JsonValue)>>>,
        fail_once: Arc<Mutex<Vec<String>>>,
        about: About,
        registry: RegistryAnswer,
    }

    /// What `GET /api/credentials/{id}` answers. `None` is the bare row of
    /// the id asked for; a 404 also refuses that id at the rotation door,
    /// as the registry does.
    type RegistryAnswer = Arc<Mutex<Option<(u16, JsonValue)>>>;

    impl StubApi {
        fn registry_answers(&self, status: u16, body: JsonValue) {
            *self.registry.lock().unwrap() = Some((status, body));
        }
        fn status(&self, slug: &str) -> String {
            self.steps
                .lock()
                .unwrap()
                .iter()
                .find(|(s, _, _)| s == slug)
                .map(|(_, st, _)| st.clone())
                .unwrap_or_default()
        }
        fn step_meta(&self, slug: &str) -> JsonValue {
            self.steps
                .lock()
                .unwrap()
                .iter()
                .find(|(s, _, _)| s == slug)
                .map(|(_, _, m)| m.clone())
                .unwrap_or_default()
        }
        /// A step completed by someone other than the broker — the
        /// host's deposit recording `delivered`.
        fn complete(&self, slug: &str, fields: JsonValue) {
            let mut steps = self.steps.lock().unwrap();
            let row = steps.iter_mut().find(|(s, _, _)| s == slug).unwrap();
            row.1 = "completed".into();
            for (k, v) in fields.as_object().unwrap() {
                row.2[k] = v.clone();
            }
        }
        fn about_the_registry_token(&self) {
            self.about.set(
                "forge-registry-push-token",
                json!("forge-registry-push-token"),
            );
        }
        /// What anyone who may edit the packet can do: write `old_token_id`
        /// through the ordinary merge door, `null` to delete it.
        async fn an_editor_writes_old_token_id(&self, job_id: &str, value: JsonValue) {
            let answer = super::super::common::api_client()
                .patch(format!("{}/api/jobs/{job_id}/metadata", self.url))
                .header("x-boss-user", an_editor())
                .json(&json!({ "old_token_id": value }))
                .send()
                .await
                .unwrap();
            assert!(answer.status().is_success(), "{}", answer.status());
        }
        fn fail_once(&self, key: &str) {
            self.fail_once.lock().unwrap().push(key.to_string());
        }
    }

    /// A caller with job write who is not the broker.
    fn an_editor() -> String {
        json!({
            "id": "emp-editor",
            "role": "platform-admin",
            "access_tier": "operator",
            "territory_account_ids": [],
            "direct_report_ids": [],
            "department": "platform",
        })
        .to_string()
    }

    fn take_failure(fail: &Mutex<Vec<String>>, key: &str) -> bool {
        let mut f = fail.lock().unwrap();
        match f.iter().position(|k| k == key) {
            Some(i) => {
                f.remove(i);
                true
            }
            None => false,
        }
    }

    /// The packet is about the credential its protocol rows are for: one
    /// with a `delivered` step is the forge host's, else the dev pod's. A
    /// test of another credential, or of a steered packet, sets `about`.
    async fn stub_api(step_rows: Vec<(&'static str, &'static str, JsonValue)>) -> StubApi {
        use axum::extract::Path;
        use axum::http::StatusCode;
        use axum::response::IntoResponse;
        use axum::{Json, Router, routing::get, routing::post, routing::put};

        let captured: Captured = Default::default();
        let rotations: Captured = Default::default();
        let job_patches: Captured = Default::default();
        let job_meta: Arc<Mutex<serde_json::Map<String, JsonValue>>> = Default::default();
        let fail_once: Arc<Mutex<Vec<String>>> = Default::default();
        let steps = Arc::new(Mutex::new(
            step_rows
                .into_iter()
                .map(|(slug, status, m)| (slug.to_string(), status.to_string(), m))
                .collect::<Vec<_>>(),
        ));
        let slug_of = |sid: &str| sid.trim_start_matches("step-").to_string();

        let off_host = steps
            .lock()
            .unwrap()
            .iter()
            .any(|(s, _, _)| s == "delivered");
        let about = About::of(if off_host {
            "forge-host-checkout-token"
        } else {
            "boss-dev-forge-token"
        });
        let about_get = about.clone();
        let (st, jm) = (steps.clone(), job_meta.clone());
        let (cap, st_put, fail_put) = (captured.clone(), steps.clone(), fail_once.clone());
        let (merge_cap, st_merge) = (captured.clone(), steps.clone());
        let (rot, fail_rot) = (rotations.clone(), fail_once.clone());
        let (jp, jm_patch) = (job_patches.clone(), job_meta.clone());
        let fail_patch = fail_once.clone();
        let registry: RegistryAnswer = Default::default();
        let (registry_get, registry_rot) = (registry.clone(), registry.clone());
        let jobs = Router::new()
            .route(
                "/api/credentials/{id}",
                get(move |Path(id): Path<String>| {
                    let answer = registry_get.lock().unwrap().clone();
                    async move {
                        let (status, body) = answer.unwrap_or((200, json!({ "id": id })));
                        (StatusCode::from_u16(status).unwrap(), Json(body))
                    }
                }),
            )
            .route(
                "/api/jobs/{id}",
                get(move |Path(id): Path<String>| {
                    let (st, jm, about) = (st.clone(), jm.clone(), about_get.clone());
                    async move {
                        let steps: Vec<JsonValue> = st
                            .lock()
                            .unwrap()
                            .iter()
                            .map(|(slug, status, metadata)| {
                                json!({
                                    "id": format!("step-{slug}"),
                                    "spec_slug": slug,
                                    "status": status,
                                    "metadata": metadata,
                                })
                            })
                            .collect();
                        let metadata = JsonValue::Object(jm.lock().unwrap().clone());
                        Json(about.stamp(json!({ "id": id, "metadata": metadata, "steps": steps })))
                    }
                }),
            )
            // The job merge door: top-level keys merge, `null` deletes.
            .route(
                "/api/jobs/{id}/metadata",
                axum::routing::patch(move |Json(body): Json<JsonValue>| {
                    let (jp, jm) = (jp.clone(), jm_patch.clone());
                    let fail = fail_patch.clone();
                    async move {
                        if take_failure(&fail, "job/metadata") {
                            return StatusCode::SERVICE_UNAVAILABLE;
                        }
                        let mut m = jm.lock().unwrap();
                        for (k, v) in body.as_object().cloned().unwrap_or_default() {
                            if v.is_null() {
                                m.remove(&k);
                            } else {
                                m.insert(k, v);
                            }
                        }
                        jp.lock().unwrap().push(("job/metadata".into(), body));
                        StatusCode::NO_CONTENT
                    }
                }),
            )
            .route(
                "/api/jobs/{id}/steps/{step_id}",
                put(
                    move |Path((id, sid)): Path<(String, String)>, Json(body): Json<JsonValue>| {
                        let (cap, st, fail) = (cap.clone(), st_put.clone(), fail_put.clone());
                        async move {
                            // The decided end state (e39a9d2a).
                            if let Some(refused) =
                                super::super::listing_stub::end_state_step_put(&id, &sid, &body)
                            {
                                return refused;
                            }
                            if take_failure(&fail, &sid) {
                                return (StatusCode::SERVICE_UNAVAILABLE, "blip").into_response();
                            }
                            if let Some(status) = body.get("status").and_then(|v| v.as_str()) {
                                let slug = slug_of(&sid);
                                if let Some(row) =
                                    st.lock().unwrap().iter_mut().find(|(s, _, _)| *s == slug)
                                {
                                    row.1 = status.to_string();
                                }
                            }
                            cap.lock().unwrap().push((sid, body));
                            Json(json!({ "ok": true })).into_response()
                        }
                    },
                ),
            )
            // The step merge door, recorded in order with the PUTs as
            // `<step>/metadata`.
            .route(
                "/api/jobs/{id}/steps/{step_id}/metadata",
                axum::routing::patch(
                    move |Path((_id, sid)): Path<(String, String)>, Json(body): Json<JsonValue>| {
                        let (cap, st) = (merge_cap.clone(), st_merge.clone());
                        async move {
                            let slug = slug_of(&sid);
                            if let Some(row) =
                                st.lock().unwrap().iter_mut().find(|(s, _, _)| *s == slug)
                            {
                                for (k, v) in body.as_object().cloned().unwrap_or_default() {
                                    row.2[k] = v;
                                }
                            }
                            cap.lock().unwrap().push((format!("{sid}/metadata"), body));
                            Json(json!({ "ok": true }))
                        }
                    },
                ),
            )
            .route(
                "/api/credentials/{id}/rotation/{phase}",
                post(
                    move |Path((id, phase)): Path<(String, String)>,
                          Json(body): Json<JsonValue>| {
                        let (rot, fail) = (rot.clone(), fail_rot.clone());
                        let undeclared = matches!(*registry_rot.lock().unwrap(), Some((404, _)));
                        async move {
                            let key = format!("{id}/{phase}");
                            if undeclared {
                                return (StatusCode::NOT_FOUND, "no credential").into_response();
                            }
                            if take_failure(&fail, &key) {
                                return (StatusCode::SERVICE_UNAVAILABLE, "blip").into_response();
                            }
                            rot.lock().unwrap().push((key, body));
                            Json(json!({ "recorded": true })).into_response()
                        }
                    },
                ),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, jobs).await.unwrap() });
        StubApi {
            url: format!("http://{addr}"),
            captured,
            rotations,
            job_patches,
            job_meta,
            steps,
            fail_once,
            about,
            registry,
        }
    }

    fn rotation_args() -> Vec<(String, Value)> {
        [
            ("forge_user", "david"),
            ("secret_namespace", "boss-dev"),
            ("secret_name", "boss-dev-forge-token"),
            ("secret_key", "token"),
            ("scopes", "write:repository"),
            ("verify_repo", "david/boss"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), Value::String(v.into())))
        .collect()
    }

    /// The signed scope step's fields: the old token by name and, as every
    /// ledger in these tests lists it, id 7.
    fn scope_metadata(old_token: Option<&str>) -> JsonValue {
        let mut metadata = json!({
            "human_only": true,
            "credential": "boss-dev-forge-token",
            "reason": "transcript exposure",
            "locations": "k8s secret boss-dev/boss-dev-forge-token",
            "consumers": "/etc/boss-train/forge.token, git credential helper",
        });
        if let Some(old) = old_token {
            metadata["old_token"] = json!(old);
            metadata["old_token_id"] = json!("7");
        }
        metadata
    }

    /// A mount rotation's steps as its scope step completes.
    fn scoped(scope: JsonValue) -> Vec<(&'static str, &'static str, JsonValue)> {
        with_scope(PENDING_PHASES, scope)
    }

    fn with_scope(
        phases: &'static [(&'static str, &'static str)],
        scope: JsonValue,
    ) -> Vec<(&'static str, &'static str, JsonValue)> {
        phases
            .iter()
            .map(|(slug, status)| match *slug {
                "scope" => (*slug, *status, scope.clone()),
                _ => (*slug, *status, json!({})),
            })
            .collect()
    }

    /// The event that scope step's completion published.
    fn scope_done_ctx(old_token: Option<&str>) -> InvocationContext {
        scope_done_with(scope_metadata(old_token))
    }

    fn scope_done_with(metadata: JsonValue) -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: "broker-rotates-the-boss-dev-forge-token".into(),
            triggering_event_id: "evt-rot-1".into(),
            triggering_topic: "step.done.credential-rotation".into(),
            event_payload: json!({
                "job_id": "7ee101aa-3267-4745-8096-06d07df7e144",
                "step_id": "step-scope",
                "kind": "credential-rotation",
                "subject_kind": "custom",
                "subject_id": "boss-dev-forge-token",
                "metadata": metadata,
            }),
        }
    }

    const PENDING_PHASES: &[(&str, &str)] = &[
        ("scope", "completed"),
        ("issue", "ready"),
        ("install", "pending"),
        ("verify", "pending"),
        ("revoke", "pending"),
    ];

    #[tokio::test]
    async fn full_rotation_mints_installs_verifies_revokes_and_records() {
        let issuer = FakeIssuer::with_tokens(vec![tok(7, "the-old-write-token", "deadbeef")]);
        // Old token's value known to the issuer so verification-by-
        // value distinguishes old from new.
        issuer
            .values
            .lock()
            .unwrap()
            .insert("the-old-write-token".into(), "old-value".into());
        let secrets = Arc::new(FakeSecrets::default());
        let (jobs_url, captured, rotations) =
            stub_jobs_api_with(scoped(scope_metadata(Some("the-old-write-token")))).await;

        let h = CredentialRotateForgejo::new(jobs_url, issuer.clone(), secrets.clone());
        h.invoke(
            &rotation_args(),
            &scope_done_ctx(Some("the-old-write-token")),
        )
        .await
        .expect("rotation succeeds");

        // Minted once, with the declared scopes, under the packet-derived name.
        let minted = issuer.minted.lock().unwrap().clone();
        assert_eq!(minted.len(), 1);
        assert_eq!(minted[0].0, "boss-dev-forge-token-7ee101aa");
        assert_eq!(minted[0].1, vec!["write:repository".to_string()]);

        // Installed: the Secret holds the minted value.
        let installed = secrets.get("boss-dev", "boss-dev-forge-token", "token");
        assert_eq!(
            installed.as_deref(),
            issuer
                .values
                .lock()
                .unwrap()
                .get("boss-dev-forge-token-7ee101aa")
                .map(String::as_str)
        );

        // Revoked: the old token is gone from the issuer.
        assert!(
            !issuer
                .tokens
                .lock()
                .unwrap()
                .iter()
                .any(|t| t.name == "the-old-write-token")
        );

        // Recorded: issue, install, verify, revoke completed in order
        // with required-at-done evidence, existing metadata kept (by the
        // merge door: it is never re-sent), and no secret value anywhere
        // in any body.
        let puts = super::super::listing_stub::fold_step_writes(&captured.lock().unwrap());
        let order: Vec<&str> = puts.iter().map(|(sid, _)| sid.as_str()).collect();
        assert_eq!(
            order,
            vec!["step-issue", "step-install", "step-verify", "step-revoke"]
        );
        for (_, body) in &puts {
            assert_eq!(body["status"], "completed");
            assert!(
                body["metadata"].get("kept").is_none(),
                "the step's own keys are not re-sent: the merge door keeps them (e39a9d2a)"
            );
            let flat = body.to_string();
            let value = issuer.values.lock().unwrap()["boss-dev-forge-token-7ee101aa"].clone();
            assert!(
                !flat.contains(&value),
                "secret value leaked into a step body: {flat}"
            );
        }
        let issue_body = &puts[0].1;
        assert!(
            issue_body["metadata"]["issued"]
                .as_str()
                .unwrap()
                .contains("boss-dev-forge-token-7ee101aa")
        );
        assert!(issue_body["metadata"]["issuer"].as_str().is_some());
        let revoke_body = &puts[3].1;
        assert!(
            revoke_body["metadata"]["confirmed_dead"]
                .as_str()
                .unwrap()
                .contains("no longer contains")
        );

        // Evented: one credential.* event per phase, in protocol
        // order, through the registry's rotation door, addressed to
        // the credential the scope step named — and no secret value
        // in any of them.
        let events = rotations.lock().unwrap().clone();
        let order: Vec<&str> = events.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(
            order,
            vec![
                "boss-dev-forge-token/minted",
                "boss-dev-forge-token/installed",
                "boss-dev-forge-token/verified",
                "boss-dev-forge-token/revoked",
            ]
        );
        let value = issuer.values.lock().unwrap()["boss-dev-forge-token-7ee101aa"].clone();
        for (path, body) in &events {
            let flat = body.to_string();
            assert!(
                !flat.contains(&value),
                "secret value leaked into a rotation event ({path}): {flat}"
            );
            assert_eq!(
                body["job_id"], "7ee101aa-3267-4745-8096-06d07df7e144",
                "every phase event chains back to its rotation packet"
            );
        }
        let minted = &events[0].1;
        assert_eq!(minted["token_name"], "boss-dev-forge-token-7ee101aa");
        assert!(minted["token_id"].is_i64());
        assert_eq!(minted["scopes"], json!(["write:repository"]));
        assert_eq!(minted["replaced_orphan"], false);
        let installed_ev = &events[1].1;
        assert_eq!(installed_ev["secret_namespace"], "boss-dev");
        assert_eq!(installed_ev["secret_name"], "boss-dev-forge-token");
        assert_eq!(installed_ev["secret_key"], "token");
        assert_eq!(
            installed_ev["value_length"].as_u64().unwrap(),
            value.len() as u64,
            "the event carries the value's LENGTH, never the value"
        );
        let verified_ev = &events[2].1;
        assert_eq!(verified_ev["verify_repo"], "david/boss");
        assert_eq!(verified_ev["method"], "api");
        let revoked_ev = &events[3].1;
        assert_eq!(revoked_ev["old_token"], "the-old-write-token");
        assert_eq!(revoked_ev["deleted_now"], true);
        assert!(
            revoked_ev["confirmed_dead"]
                .as_str()
                .unwrap()
                .contains("no longer contains")
        );
    }

    #[tokio::test]
    async fn a_refused_flip_after_the_proof_records_credential_verified_once() {
        // Backlog f82a6534 (review 16374d06 of car 2efc70d1): the guard
        // keyed on the verify STEP, which a refused flip leaves open, so
        // every redelivery proved the token again and recorded another
        // `credential.verified` — sixteen for one rotation. Each flip the
        // firing makes after the event: issue's and verify's.
        for refused in ["step-issue", "step-verify"] {
            let issuer = FakeIssuer::with_tokens(vec![]);
            let secrets = Arc::new(FakeSecrets::default());
            let api = stub_api(
                PENDING_PHASES
                    .iter()
                    .map(|(slug, status)| (*slug, *status, json!({})))
                    .collect(),
            )
            .await;
            let h = CredentialRotateForgejo::new(api.url.clone(), issuer.clone(), secrets);

            api.fail_once(refused);
            let err = h
                .invoke(&rotation_args(), &scope_done_ctx(None))
                .await
                .expect_err("the refused flip fails this firing");
            assert!(!err.is_permanent(), "{refused}: retryable: {err:?}");
            assert_ne!(api.status("verify"), "completed", "{refused}");

            // The redelivery finishes the flips.
            h.invoke(&rotation_args(), &scope_done_ctx(None))
                .await
                .unwrap_or_else(|e| panic!("{refused}: the redelivery lands: {e:?}"));
            assert_eq!(api.status("verify"), "completed", "{refused}");
            let verified = api
                .rotations
                .lock()
                .unwrap()
                .iter()
                .filter(|(p, _)| p == "boss-dev-forge-token/verified")
                .count();
            assert_eq!(
                verified, 1,
                "{refused}: one rotation records one credential.verified, however \
                 many firings it takes to flip its steps"
            );
        }
    }

    #[tokio::test]
    async fn redelivery_after_a_finished_rotation_mints_nothing() {
        // The issuer already holds this packet's token and the Secret
        // holds its value; every phase step is already completed.
        let sha = "sha1-of-boss-dev-forge-token-7ee101aa-101";
        let issuer = FakeIssuer::with_tokens(vec![tok(
            101,
            "boss-dev-forge-token-7ee101aa",
            last_eight(sha),
        )]);
        issuer
            .values
            .lock()
            .unwrap()
            .insert("boss-dev-forge-token-7ee101aa".into(), sha.into());
        let secrets = FakeSecrets::seeded("boss-dev", "boss-dev-forge-token", "token", sha);
        const ALL_DONE: &[(&str, &str)] = &[
            ("scope", "completed"),
            ("issue", "completed"),
            ("install", "completed"),
            ("verify", "completed"),
            ("revoke", "completed"),
        ];
        let (jobs_url, captured, rotations) = stub_jobs_api(ALL_DONE).await;

        let h = CredentialRotateForgejo::new(jobs_url, issuer.clone(), secrets);
        h.invoke(&rotation_args(), &scope_done_ctx(None))
            .await
            .expect("idempotent re-run succeeds");

        assert!(issuer.minted.lock().unwrap().is_empty(), "no second mint");
        assert!(captured.lock().unwrap().is_empty(), "no step rewrites");
        assert!(
            rotations.lock().unwrap().is_empty(),
            "a finished rotation redelivered emits NOTHING — every phase's step \
             is recorded, so every phase's event already is too"
        );
    }

    #[tokio::test]
    async fn a_lost_value_replay_retires_the_orphan_and_mints_again() {
        // Prior attempt minted (id 55) then died before the Secret
        // write — the Secret is empty, the value unrecoverable.
        let issuer =
            FakeIssuer::with_tokens(vec![tok(55, "boss-dev-forge-token-7ee101aa", "51gone55")]);
        *issuer.next_id.lock().unwrap() = 100;
        let secrets = Arc::new(FakeSecrets::default());
        let (jobs_url, _captured, rotations) = stub_jobs_api(PENDING_PHASES).await;

        let h = CredentialRotateForgejo::new(jobs_url, issuer.clone(), secrets.clone());
        h.invoke(&rotation_args(), &scope_done_ctx(None))
            .await
            .expect("replay succeeds");

        let toks = issuer.tokens.lock().unwrap().clone();
        let mine: Vec<_> = toks
            .iter()
            .filter(|t| t.name == "boss-dev-forge-token-7ee101aa")
            .collect();
        assert_eq!(mine.len(), 1, "exactly one rotation token survives");
        assert_ne!(mine[0].id, 55, "the orphan was retired");
        assert!(
            secrets
                .get("boss-dev", "boss-dev-forge-token", "token")
                .is_some()
        );

        // The replacement mint is evented and says it retired an
        // orphan; no old_token was named, so nothing claims a revoke.
        let events = rotations.lock().unwrap().clone();
        let order: Vec<&str> = events.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(
            order,
            vec![
                "boss-dev-forge-token/minted",
                "boss-dev-forge-token/installed",
                "boss-dev-forge-token/verified",
            ]
        );
        assert_eq!(events[0].1["replaced_orphan"], true);
    }

    #[tokio::test]
    async fn a_failed_verification_stops_before_anything_destructive() {
        struct UnverifiableIssuer(Arc<FakeIssuer>);
        #[async_trait]
        impl ForgeTokenIssuer for UnverifiableIssuer {
            async fn list_tokens(&self, u: &str) -> Result<Vec<TokenInfo>, String> {
                self.0.list_tokens(u).await
            }
            async fn create_token(
                &self,
                u: &str,
                n: &str,
                s: &[String],
            ) -> Result<MintedToken, String> {
                self.0.create_token(u, n, s).await
            }
            async fn delete_token(&self, u: &str, t: i64) -> Result<bool, String> {
                self.0.delete_token(u, t).await
            }
            async fn repo_readable_with(&self, _t: &str, _r: &str) -> Result<bool, String> {
                Ok(false)
            }
        }
        let inner = FakeIssuer::with_tokens(vec![tok(7, "the-old-write-token", "deadbeef")]);
        let secrets = Arc::new(FakeSecrets::default());
        let (jobs_url, captured, rotations) =
            stub_jobs_api_with(scoped(scope_metadata(Some("the-old-write-token")))).await;

        let h = CredentialRotateForgejo::new(
            jobs_url,
            Arc::new(UnverifiableIssuer(inner.clone())),
            secrets,
        );
        let err = h
            .invoke(
                &rotation_args(),
                &scope_done_ctx(Some("the-old-write-token")),
            )
            .await
            .expect_err("verification failure is an error");
        assert!(matches!(err, HandlerError::Downstream(_)));

        // The old token survives and no packet step was touched.
        assert!(
            inner
                .tokens
                .lock()
                .unwrap()
                .iter()
                .any(|t| t.name == "the-old-write-token")
        );
        assert!(captured.lock().unwrap().is_empty());
        // The mint and install DID happen and are on the record; the
        // verification never became true, so no `verified` — and
        // nothing destructive ran, so no `revoked`.
        let order: Vec<String> = rotations
            .lock()
            .unwrap()
            .iter()
            .map(|(path, _)| path.clone())
            .collect();
        assert_eq!(
            order,
            vec![
                "boss-dev-forge-token/minted",
                "boss-dev-forge-token/installed",
            ]
        );
    }

    #[tokio::test]
    async fn naming_the_new_token_as_old_is_refused_permanently() {
        let issuer = FakeIssuer::with_tokens(vec![]);
        let secrets = Arc::new(FakeSecrets::default());
        let (jobs_url, _c, _r) = stub_jobs_api_with(scoped(scope_metadata(Some(
            "boss-dev-forge-token-7ee101aa",
        ))))
        .await;
        let h = CredentialRotateForgejo::new(jobs_url, issuer, secrets);
        let err = h
            .invoke(
                &rotation_args(),
                &scope_done_ctx(Some("boss-dev-forge-token-7ee101aa")),
            )
            .await
            .expect_err("self-revocation is refused");
        assert!(err.is_permanent(), "got {err:?}");
    }

    #[tokio::test]
    async fn a_rotation_that_cannot_name_its_credential_fails_before_any_mint() {
        let issuer = FakeIssuer::with_tokens(vec![]);
        let secrets = Arc::new(FakeSecrets::default());
        let (jobs_url, _c, rotations) = stub_jobs_api(PENDING_PHASES).await;
        let h = CredentialRotateForgejo::new(jobs_url, issuer.clone(), secrets);
        let mut ctx = scope_done_ctx(None);
        // No Subject, and no restatement of one.
        ctx.event_payload["metadata"]
            .as_object_mut()
            .unwrap()
            .remove("credential");
        ctx.event_payload["subject_id"] = json!("");
        let err = h
            .invoke(&rotation_args(), &ctx)
            .await
            .expect_err("an unnameable rotation is an authoring fault");
        assert!(err.is_permanent(), "got {err:?}");
        assert!(
            issuer.minted.lock().unwrap().is_empty(),
            "the refusal comes BEFORE any side effect"
        );
        assert!(rotations.lock().unwrap().is_empty());
    }

    /// Backlog f9d686ee. The registry was first met when the mint was
    /// recorded, so a rotation of an id it does not hold left a live token
    /// nothing declares. The row is read first now: with none, or with no
    /// readable answer, the forge and the Secret are left as they were.
    /// Absence is refused for good; every other bad answer is retried.
    /// Both plans that mint are held to it, and the one that replaces an
    /// earlier firing's orphan deletes nothing either.
    #[tokio::test]
    async fn no_registry_row_or_no_readable_answer_touches_nothing_on_the_forge() {
        let name = "boss-dev-forge-token-7ee101aa";
        for (status, body, for_good) in [
            (404, json!("no credential"), true),
            (403, json!(null), false),
            (500, json!("storage"), false),
            (503, json!("blip"), false),
            (200, json!(null), false),
            (
                200,
                json!({ "data": {"id": "boss-dev-forge-token"} }),
                false,
            ),
            (200, json!({ "id": ELSEWHERE }), false),
        ] {
            for orphan in [false, true] {
                let why = format!("{status} {body}, orphan {orphan}");
                let mut ledger = vec![tok(7, "the-old-write-token", "deadbeef")];
                if orphan {
                    ledger.push(tok(55, name, "51gone55"));
                }
                let issuer = FakeIssuer::with_tokens(ledger.clone());
                let secrets = Arc::new(FakeSecrets::default());
                let api = stub_api(scoped(scope_metadata(Some("the-old-write-token")))).await;
                api.registry_answers(status, body.clone());
                let h =
                    CredentialRotateForgejo::new(api.url.clone(), issuer.clone(), secrets.clone());
                let err = h
                    .invoke(
                        &rotation_args(),
                        &scope_done_ctx(Some("the-old-write-token")),
                    )
                    .await
                    .expect_err(&why);
                assert!(issuer.minted.lock().unwrap().is_empty(), "{why}: minted");
                assert!(issuer.deleted.lock().unwrap().is_empty(), "{why}: deleted");
                assert_eq!(*issuer.tokens.lock().unwrap(), ledger, "{why}");
                assert!(secrets.map.lock().unwrap().is_empty(), "{why}");
                assert!(api.rotations.lock().unwrap().is_empty(), "{why}");
                assert!(api.captured.lock().unwrap().is_empty(), "{why}");
                assert_eq!(err.is_permanent(), for_good, "{why}: {err}");
                assert!(err.to_string().contains("boss-dev-forge-token"), "{err}");
                // A refusal for good says the signed packet is spent and
                // what follows it; a retried one must not (f16dabc4 F2).
                for spent in [
                    "will not fire again",
                    "abandoned = \"true\"",
                    "new rotate-a-credential packet",
                ] {
                    assert_eq!(
                        err.to_string().contains(spent),
                        for_good,
                        "{why}: `{spent}`: {err}"
                    );
                }
                // What an earlier firing left on the forge is named.
                assert_eq!(
                    err.to_string().contains(&format!("{name} (id 55)")),
                    for_good && orphan,
                    "{why}: {err}"
                );
            }
        }
    }

    /// The retry after an unreadable registry mints once, as if the first
    /// firing had not happened.
    #[tokio::test]
    async fn a_registry_that_answers_on_the_retry_lets_the_rotation_finish_once() {
        let issuer = FakeIssuer::with_tokens(vec![]);
        let secrets = Arc::new(FakeSecrets::default());
        let api = stub_api(scoped(scope_metadata(None))).await;
        api.registry_answers(503, json!("blip"));
        let h = CredentialRotateForgejo::new(api.url.clone(), issuer.clone(), secrets);
        h.invoke(&rotation_args(), &scope_done_ctx(None))
            .await
            .expect_err("the registry is dark");
        *api.registry.lock().unwrap() = None;
        h.invoke(&rotation_args(), &scope_done_ctx(None))
            .await
            .expect("the registry answers");
        assert_eq!(issuer.minted.lock().unwrap().len(), 1);
        assert!(issuer.deleted.lock().unwrap().is_empty());
        assert_eq!(api.status("verify"), "completed");
    }

    /// A rotation whose token an earlier firing installed mints nothing, so
    /// it does not wait on the registry read: it finishes as it did before
    /// f9d686ee, the old token's revoke included.
    #[tokio::test]
    async fn a_resumed_rotation_that_mints_nothing_does_not_read_the_registry() {
        let issuer = FakeIssuer::with_tokens(vec![tok(7, "the-old-write-token", "deadbeef")]);
        let secrets = Arc::new(FakeSecrets::default());
        let api = stub_api(scoped(scope_metadata(Some("the-old-write-token")))).await;
        api.fail_once("boss-dev-forge-token/installed");
        let h = CredentialRotateForgejo::new(api.url.clone(), issuer.clone(), secrets);
        let ctx = scope_done_ctx(Some("the-old-write-token"));
        h.invoke(&rotation_args(), &ctx)
            .await
            .expect_err("dies after the Secret write");
        api.registry_answers(503, json!("blip"));
        h.invoke(&rotation_args(), &ctx)
            .await
            .expect("the resume converges");
        assert_eq!(issuer.minted.lock().unwrap().len(), 1, "no second mint");
        assert_eq!(*issuer.deleted.lock().unwrap(), vec![7]);
        assert_eq!(api.status("revoke"), "completed");
    }

    /// Backlog fb38a691. This handler read the scope step's `credential`
    /// BEFORE the Subject, so an edited field recorded one credential's
    /// mint and revoke as another's. The Subject is the credential now:
    /// steered either way, by the firing's fields or by the record's, it
    /// mints nothing, writes no Secret, revokes nothing and records
    /// nothing.
    #[tokio::test]
    async fn a_packet_steered_off_its_subject_mints_nothing_and_revokes_nothing() {
        // This handler's rules hand it no credential id: the rule's `when`
        // is the declaration, so the Subject that fired it is the
        // credential and everything else must agree with it.
        let this = "boss-dev-forge-token";
        for (subject, restated) in steerings(this) {
            for on_the_packet in [false, true] {
                let issuer =
                    FakeIssuer::with_tokens(vec![tok(7, "the-old-write-token", "deadbeef")]);
                let secrets = Arc::new(FakeSecrets::default());
                let api = stub_api(scoped(scope_metadata(Some("the-old-write-token")))).await;
                let mut ctx = scope_done_ctx(Some("the-old-write-token"));
                if on_the_packet {
                    api.about.set(&subject, restated.clone());
                } else {
                    ctx.event_payload["subject_id"] = json!(subject);
                    ctx.event_payload["metadata"]["credential"] = restated.clone();
                }
                let h =
                    CredentialRotateForgejo::new(api.url.clone(), issuer.clone(), secrets.clone());
                let r = h.invoke(&rotation_args(), &ctx).await;
                let why = format!("{subject} restated {restated}, on_the_packet {on_the_packet}");
                assert!(
                    r.as_ref().is_err_and(HandlerError::is_permanent),
                    "{why}: {r:?}"
                );
                assert!(issuer.minted.lock().unwrap().is_empty(), "{why}");
                assert!(still_listed(&issuer, "the-old-write-token"), "{why}");
                assert!(secrets.get("boss-dev", this, "token").is_none(), "{why}");
                assert!(api.rotations.lock().unwrap().is_empty(), "{why}");
                assert!(api.captured.lock().unwrap().is_empty(), "{why}");
            }
        }
    }

    /// The delivery firing revokes, and reads what it revokes off the
    /// packet's scope step: steered there, it revokes nothing.
    #[tokio::test]
    async fn a_delivery_on_a_packet_steered_off_its_subject_revokes_nothing() {
        for (subject, restated) in steerings("forge-host-checkout-token") {
            let issuer = leaked_ledger();
            let secrets = Arc::new(FakeSecrets::default());
            let api = stub_api(off_host_phases()).await;
            let h = scoped_and_delivered(&issuer, &secrets, &api).await;
            let recorded = api.rotations.lock().unwrap().len();
            api.about.set(&subject, restated.clone());
            let r = h.invoke(&off_host_args(), &delivery_ctx(&api)).await;
            assert!(
                r.as_ref().is_err_and(HandlerError::is_permanent),
                "{subject} restated {restated}: {r:?}"
            );
            assert!(still_listed(&issuer, "push-20260818"));
            assert_eq!(api.rotations.lock().unwrap().len(), recorded);
            assert_eq!(api.status("revoke"), "pending");
        }
    }

    // ----- off-host delivery (design 1c90d183) -----

    #[test]
    fn a_spared_name_matches_exactly_or_by_its_declared_prefix() {
        let spare = parse_spare("boss-gcp, boss-dev-forge-token-*");
        assert!(is_spared("boss-gcp", &spare));
        assert!(is_spared("boss-dev-forge-token-7ee101aa", &spare));
        assert!(!is_spared("boss-gcp-2", &spare), "an exact entry is exact");
        assert!(!is_spared("push-20260818", &spare));
        assert!(parse_spare("").is_empty());
    }

    #[test]
    fn the_revoke_gate_waits_for_an_off_host_delivery_and_refuses_a_wrong_one() {
        let installed = credential_fingerprint("the synthetic installed value");
        assert_eq!(
            revoke_gate(Delivery::Mount, None, &installed),
            RevokeGate::Open
        );
        assert_eq!(
            revoke_gate(Delivery::OffHost, None, &installed),
            RevokeGate::AwaitDelivery
        );
        assert_eq!(
            revoke_gate(Delivery::OffHost, Some(&installed), &installed),
            RevokeGate::Open
        );
        match revoke_gate(Delivery::OffHost, Some("not a fingerprint"), &installed) {
            // What the host recorded is a string its completer chose, so
            // the refusal does not repeat it.
            RevokeGate::Refused(why) => assert!(!why.contains("not a fingerprint"), "{why}"),
            other => panic!("a wrong delivery is refused: {other:?}"),
        }
    }

    fn off_host_args() -> Vec<(String, Value)> {
        [
            ("forge_user", "david"),
            ("secret_namespace", "boss"),
            ("secret_name", "forge-host-checkout-token"),
            ("secret_key", "token"),
            ("scopes", "write:repository"),
            ("verify_repo", "david/boss"),
            ("delivery", "off-host"),
            ("spare", "boss-gcp,boss-dev-forge-token-*"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), Value::String(v.into())))
        .collect()
    }

    const PACKET: &str = "c4fe0001-aaaa-bbbb-cccc-000000000001";
    const NEW_NAME: &str = "forge-host-checkout-token-c4fe0001";
    /// The leaked token the off-host scopes name by `old_token`.
    const OLD_NAME: &str = "push-20260818";

    fn off_host_scope_metadata(old_token: &str) -> JsonValue {
        json!({
            "human_only": true,
            "credential": "forge-host-checkout-token",
            "reason": "leaked into the forge-converge journal",
            "locations": "the forge host checkout",
            "consumers": "forge-converge, publish-github-pr, the tenant-source check",
            "old_token": old_token,
            "old_token_id": "7",
        })
    }

    fn off_host_ctx(kind: &str, metadata: JsonValue) -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: "broker-rotates-the-forge-host-checkout-token".into(),
            triggering_event_id: "evt-fh-1".into(),
            triggering_topic: format!("step.done.{kind}"),
            event_payload: json!({
                "job_id": PACKET,
                "step_id": "step-scope",
                "kind": kind,
                "subject_kind": "custom",
                "subject_id": "forge-host-checkout-token",
                "metadata": metadata,
            }),
        }
    }

    /// The leaked token and an unrelated one, as the issuer lists them.
    fn leaked_ledger() -> Arc<FakeIssuer> {
        let issuer = FakeIssuer::with_tokens(vec![
            tok(7, "push-20260818", "1eaked01"),
            tok(8, "boss-gcp", "c0nduct0"),
        ]);
        issuer
            .values
            .lock()
            .unwrap()
            .insert("push-20260818".into(), "old-value".into());
        issuer
    }

    fn still_listed(issuer: &FakeIssuer, name: &str) -> bool {
        issuer.tokens.lock().unwrap().iter().any(|t| t.name == name)
    }

    #[tokio::test]
    async fn an_off_host_rotation_stops_before_revoke_until_the_host_records_delivery() {
        let issuer = leaked_ledger();
        let secrets = Arc::new(FakeSecrets::default());
        let (jobs_url, captured, rotations) = stub_jobs_api_with(with_scope(
            OFF_HOST_PHASES,
            off_host_scope_metadata(OLD_NAME),
        ))
        .await;
        let h = CredentialRotateForgejo::new(jobs_url, issuer.clone(), secrets.clone());
        h.invoke(
            &off_host_args(),
            &off_host_ctx("credential-rotation", off_host_scope_metadata(OLD_NAME)),
        )
        .await
        .expect("the first three phases run");

        assert!(
            secrets
                .get("boss", "forge-host-checkout-token", "token")
                .is_some(),
            "minted and installed into the declared Secret"
        );
        assert!(
            still_listed(&issuer, "push-20260818"),
            "NOTHING is revoked before the host has the new value: the forge fetch, the \
             publish and the tenant check read a file the host fills on its next pass"
        );
        let puts = super::super::listing_stub::fold_step_writes(&captured.lock().unwrap());
        let order: Vec<&str> = puts.iter().map(|(sid, _)| sid.as_str()).collect();
        assert_eq!(order, vec!["step-issue", "step-install", "step-verify"]);
        assert_eq!(
            puts[1].1["metadata"]["delivery"], "off-host",
            "the install step says how the value travels on — the field the protocol's \
             `delivered` step gates on"
        );
        let events: Vec<String> = rotations
            .lock()
            .unwrap()
            .iter()
            .map(|(p, _)| p.clone())
            .collect();
        assert_eq!(
            events,
            vec![
                "forge-host-checkout-token/minted",
                "forge-host-checkout-token/installed",
                "forge-host-checkout-token/verified",
            ],
            "no `revoked` before delivery"
        );
    }

    const DELIVERED_FIXTURE: &str = "sha1-of-the-new-forge-host-token-ab12cd34";

    /// The Secret already holds this packet's token (the scope firing
    /// ran), and the host has recorded delivery.
    async fn delivered_with_identifiers(
        identifiers: JsonValue,
        old: &str,
    ) -> (
        Arc<FakeIssuer>,
        Captured,
        Captured,
        Result<(), HandlerError>,
    ) {
        let issuer = leaked_ledger();
        let sha = DELIVERED_FIXTURE;
        issuer
            .tokens
            .lock()
            .unwrap()
            .push(tok(101, NEW_NAME, last_eight(sha)));
        issuer
            .values
            .lock()
            .unwrap()
            .insert(NEW_NAME.into(), sha.into());
        let secrets = FakeSecrets::seeded("boss", "forge-host-checkout-token", "token", sha);
        let api = stub_api(vec![
            ("scope", "completed", off_host_scope_metadata(old)),
            ("issue", "completed", json!({})),
            ("install", "completed", json!({ "delivery": "off-host" })),
            ("verify", "completed", json!({})),
            ("delivered", "completed", identifiers.clone()),
            ("revoke", "ready", json!({})),
        ])
        .await;
        let h = CredentialRotateForgejo::new(api.url.clone(), issuer.clone(), secrets);
        let got = h
            .invoke(
                &off_host_args(),
                &off_host_ctx("credential-delivery", identifiers),
            )
            .await;
        (issuer, api.captured, api.rotations, got)
    }

    async fn delivered_case(
        delivered_value: &str,
        old: &str,
    ) -> (
        Arc<FakeIssuer>,
        Captured,
        Captured,
        Result<(), HandlerError>,
    ) {
        delivered_with_identifiers(
            json!({ "delivered_fingerprint": credential_fingerprint(delivered_value) }),
            old,
        )
        .await
    }

    #[tokio::test]
    async fn off_host_revoke_requires_matching_fingerprint_evidence() {
        let fingerprint = credential_fingerprint(DELIVERED_FIXTURE);
        let (issuer, _, rotations, result) =
            delivered_with_identifiers(json!({ "delivered_fingerprint": fingerprint }), OLD_NAME)
                .await;
        result.expect("fingerprint-only delivery is accepted");
        assert!(!still_listed(&issuer, "push-20260818"));
        assert!(still_listed(&issuer, NEW_NAME));
        assert_eq!(rotations.lock().unwrap().len(), 1);

        for identifiers in [
            json!({ "delivered_fingerprint": credential_fingerprint("different fixture") }),
            // The retired last eight, right or not, stands in for no
            // fingerprint: alone, or beside one that is not usable.
            json!({ "delivered_last_eight": "ab12cd34" }),
            json!({ "delivered_fingerprint": "", "delivered_last_eight": "ab12cd34" }),
            json!({ "delivered_fingerprint": 42, "delivered_last_eight": "ab12cd34" }),
            json!({}),
        ] {
            let (issuer, writes, rotations, result) =
                delivered_with_identifiers(identifiers, OLD_NAME).await;
            let error = result.expect_err("invalid fingerprint evidence must fail closed");
            assert!(error.is_permanent(), "{error:?}");
            assert!(still_listed(&issuer, "push-20260818"));
            assert!(still_listed(&issuer, NEW_NAME));
            assert!(writes.lock().unwrap().is_empty());
            assert!(rotations.lock().unwrap().is_empty());
        }
    }

    /// The fingerprint alone decides (backlog 0d9a9b86, design c55a1862
    /// D3): `delivered_last_eight` is a key nothing reads, so one beside
    /// a matching fingerprint neither helps nor hinders the revoke.
    #[tokio::test]
    async fn a_retired_last_eight_beside_a_matching_fingerprint_is_not_read() {
        let (issuer, _c, rotations, got) = delivered_with_identifiers(
            json!({
                "delivered_fingerprint": credential_fingerprint(DELIVERED_FIXTURE),
                "delivered_last_eight": "00000000",
            }),
            OLD_NAME,
        )
        .await;
        got.expect("the fingerprint is the Secret's value");
        assert!(!still_listed(&issuer, "push-20260818"));
        assert!(still_listed(&issuer, NEW_NAME));
        assert_eq!(
            rotations.lock().unwrap()[0].1["delivery_witness"],
            "delivered_fingerprint"
        );
    }

    /// The same refusal when it is the SCOPE firing that is redelivered
    /// after the host completed `delivered`: the record is read off the
    /// packet there, and one that names no fingerprint is refused, not
    /// waited on for a delivery that can never be recorded again.
    #[tokio::test]
    async fn a_scope_redelivery_over_a_delivery_without_a_fingerprint_revokes_nothing() {
        let issuer = leaked_ledger();
        let secrets = Arc::new(FakeSecrets::default());
        let api = stub_api(off_host_phases()).await;
        let h = scoped_and_delivered(&issuer, &secrets, &api).await;
        let installed = secrets
            .get("boss", "forge-host-checkout-token", "token")
            .expect("installed");
        // Written over the record, not merged into it: the fingerprint the
        // helper recorded would otherwise stay beside the last eight.
        api.steps
            .lock()
            .unwrap()
            .iter_mut()
            .find(|(s, _, _)| s == "delivered")
            .unwrap()
            .2 = json!({ "delivered_last_eight": last_eight(&installed) });
        let recorded = api.rotations.lock().unwrap().len();
        let err = h
            .invoke(
                &off_host_args(),
                &off_host_ctx("credential-rotation", off_host_scope_metadata(OLD_NAME)),
            )
            .await
            .expect_err("the record names no installed value");
        assert!(err.is_permanent(), "{err:?}");
        assert!(still_listed(&issuer, "push-20260818"));
        assert!(still_listed(&issuer, NEW_NAME));
        assert_eq!(api.rotations.lock().unwrap().len(), recorded);
        assert_ne!(api.status("revoke"), "completed");
    }

    #[tokio::test]
    async fn a_recorded_delivery_revokes_the_token_the_scope_named() {
        let (issuer, captured, rotations, got) = delivered_case(DELIVERED_FIXTURE, OLD_NAME).await;
        got.expect("delivery recorded with the Secret's fingerprint: revoke");
        assert!(
            !still_listed(&issuer, "push-20260818"),
            "the token the scope named is revoked"
        );
        assert!(still_listed(&issuer, "boss-gcp"), "nothing else is");
        assert!(still_listed(&issuer, NEW_NAME), "the replacement survives");
        assert!(
            issuer.minted.lock().unwrap().is_empty(),
            "a delivery firing never mints"
        );
        let puts = super::super::listing_stub::fold_step_writes(&captured.lock().unwrap());
        let order: Vec<&str> = puts.iter().map(|(sid, _)| sid.as_str()).collect();
        assert_eq!(
            order,
            vec!["step-revoke"],
            "only the step still open is written"
        );
        assert!(
            puts[0].1["metadata"]["revoked"]
                .as_str()
                .unwrap()
                .contains("push-20260818"),
            "{:?}",
            puts[0].1
        );
        let events = rotations.lock().unwrap().clone();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].0, "forge-host-checkout-token/revoked");
        assert_eq!(events[0].1["old_token"], "push-20260818");
        assert_eq!(events[0].1["old_token_id"], 7);
        assert!(
            events[0].1.get("old_token_last_eight").is_none()
                && events[0].1.get("delivered_last_eight").is_none(),
            "the event names tokens without their last eight: {:?}",
            events[0].1
        );
    }

    #[tokio::test]
    async fn a_delivery_of_some_other_value_is_refused_and_revokes_nothing() {
        let (issuer, _c, rotations, got) =
            delivered_case("some other synthetic value", OLD_NAME).await;
        let err = got.expect_err("the host delivered something the Secret does not hold");
        assert!(err.is_permanent(), "{err:?}");
        assert!(still_listed(&issuer, "push-20260818"));
        assert!(rotations.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_scope_that_names_the_replacement_revokes_nothing() {
        // The replacement's own name given as the old token.
        let (issuer, _c, _r, got) = delivered_case(DELIVERED_FIXTURE, NEW_NAME).await;
        let err = got.expect_err("the scope named the replacement");
        assert!(err.is_permanent(), "{err:?}");
        assert!(still_listed(&issuer, NEW_NAME));
        assert!(still_listed(&issuer, "push-20260818"));
    }

    #[tokio::test]
    async fn a_delivery_before_the_secret_holds_this_packets_token_mints_nothing() {
        let issuer = leaked_ledger();
        let secrets = Arc::new(FakeSecrets::default());
        let (jobs_url, _c, rotations) = stub_jobs_api_with(vec![
            ("scope", "completed", off_host_scope_metadata(OLD_NAME)),
            (
                "delivered",
                "completed",
                json!({ "delivered_fingerprint": credential_fingerprint(DELIVERED_FIXTURE) }),
            ),
        ])
        .await;
        let h = CredentialRotateForgejo::new(jobs_url, issuer.clone(), secrets);
        let err = h
            .invoke(
                &off_host_args(),
                &off_host_ctx(
                    "credential-delivery",
                    json!({ "delivered_fingerprint": credential_fingerprint(DELIVERED_FIXTURE) }),
                ),
            )
            .await
            .expect_err("nothing was installed for this packet");
        assert!(err.is_permanent(), "{err:?}");
        assert!(issuer.minted.lock().unwrap().is_empty());
        assert!(rotations.lock().unwrap().is_empty());
        assert!(still_listed(&issuer, "push-20260818"));
    }

    #[tokio::test]
    async fn an_old_token_that_names_nothing_or_a_spared_token_refuses_before_the_mint() {
        for (old, id, why) in [
            ("no-such-token", "70", "no token answers to it"),
            (
                "boss-gcp",
                "8",
                "it is the conductor's token, declared to another consumer",
            ),
        ] {
            let issuer = leaked_ledger();
            let secrets = Arc::new(FakeSecrets::default());
            let mut scope = off_host_scope_metadata(old);
            scope["old_token_id"] = json!(id);
            let (jobs_url, _c, rotations) =
                stub_jobs_api_with(with_scope(OFF_HOST_PHASES, scope.clone())).await;
            let h = CredentialRotateForgejo::new(jobs_url, issuer.clone(), secrets.clone());
            let err = h
                .invoke(
                    &off_host_args(),
                    &off_host_ctx("credential-rotation", scope),
                )
                .await
                .expect_err(why);
            assert!(err.is_permanent(), "{why}: {err:?}");
            assert!(
                issuer.minted.lock().unwrap().is_empty(),
                "{why}: refused BEFORE the mint, so a typo costs nothing"
            );
            assert!(rotations.lock().unwrap().is_empty(), "{why}");
            assert!(
                secrets
                    .get("boss", "forge-host-checkout-token", "token")
                    .is_none(),
                "{why}"
            );
        }
    }

    #[tokio::test]
    async fn a_delivery_firing_on_a_mount_delivered_credential_is_refused() {
        let issuer = FakeIssuer::with_tokens(vec![]);
        let secrets = Arc::new(FakeSecrets::default());
        let (jobs_url, _c, _r) = stub_jobs_api(PENDING_PHASES).await;
        let h = CredentialRotateForgejo::new(jobs_url, issuer, secrets);
        let err = h
            .invoke(
                &rotation_args(),
                &off_host_ctx(
                    "credential-delivery",
                    json!({ "delivered_fingerprint": credential_fingerprint(DELIVERED_FIXTURE) }),
                ),
            )
            .await
            .expect_err("a mount credential has no delivery step to wait on");
        assert!(err.is_permanent(), "{err:?}");
    }

    /// Backlog 0d9a9b86 (design c55a1862 D4): the rotate-a-credential row
    /// stopped offering `old_token_last_eight` at v11 (published
    /// 2026-12-13T14:55Z), and no broker resolves it any more. Ignored, it
    /// would let a rotation mint and then revoke nothing while its scoper
    /// expects the old token dead, so a scope that still carries it is
    /// refused: on the scope firing before the mint, and on the host's
    /// delivery firing before the revoke. The refusal names the field and
    /// the field to use, and repeats none of the eight.
    #[tokio::test]
    async fn a_scope_naming_the_old_token_by_its_last_eight_is_refused_before_anything() {
        let issuer = FakeIssuer::with_tokens(vec![tok(7, "the-old-write-token", "deadbeef")]);
        let secrets = Arc::new(FakeSecrets::default());
        let mut scope = scope_metadata(None);
        scope["old_token_last_eight"] = json!("deadbeef");
        let api = stub_api(scoped(scope.clone())).await;
        let h = CredentialRotateForgejo::new(api.url.clone(), issuer.clone(), secrets.clone());
        let err = h
            .invoke(&rotation_args(), &scope_done_with(scope))
            .await
            .expect_err("the retired field is refused, not resolved");
        assert!(err.is_permanent(), "{err:?}");
        let said = format!("{err} {err:?}");
        assert!(
            said.contains("old_token_last_eight") && said.contains("v11"),
            "the refusal names the retired field and the version that dropped it: {said}"
        );
        assert!(!said.contains("deadbeef"), "{said}");
        assert!(issuer.minted.lock().unwrap().is_empty(), "before the mint");
        assert!(still_listed(&issuer, "the-old-write-token"));
        assert!(api.rotations.lock().unwrap().is_empty(), "no event at all");
        assert!(api.captured.lock().unwrap().is_empty(), "no step write");
        assert!(api.job_patches.lock().unwrap().is_empty(), "no annotation");
        assert!(
            secrets
                .get("boss-dev", "boss-dev-forge-token", "token")
                .is_none()
        );

        // Off-host: the packet's scope step carries the old name, the Secret
        // holds this packet's token and the host recorded its delivery.
        let issuer = leaked_ledger();
        issuer
            .tokens
            .lock()
            .unwrap()
            .push(tok(101, NEW_NAME, "ab12cd34"));
        let secrets = FakeSecrets::seeded(
            "boss",
            "forge-host-checkout-token",
            "token",
            DELIVERED_FIXTURE,
        );
        let delivered =
            json!({ "delivered_fingerprint": credential_fingerprint(DELIVERED_FIXTURE) });
        let mut scope = off_host_scope_metadata(OLD_NAME);
        scope["old_token_last_eight"] = json!("1eaked01");
        let (jobs_url, captured, rotations) = stub_jobs_api_with(vec![
            ("scope", "completed", scope),
            ("issue", "completed", json!({})),
            ("install", "completed", json!({ "delivery": "off-host" })),
            ("verify", "completed", json!({})),
            ("delivered", "completed", delivered.clone()),
            ("revoke", "ready", json!({})),
        ])
        .await;
        let err = CredentialRotateForgejo::new(jobs_url, issuer.clone(), secrets)
            .invoke(
                &off_host_args(),
                &off_host_ctx("credential-delivery", delivered),
            )
            .await
            .expect_err("the packet's scope step names the old token by its last eight");
        assert!(err.is_permanent(), "{err:?}");
        assert!(!format!("{err} {err:?}").contains("1eaked01"), "{err:?}");
        assert!(still_listed(&issuer, "push-20260818"), "nothing is revoked");
        assert!(rotations.lock().unwrap().is_empty());
        assert!(captured.lock().unwrap().is_empty());
    }

    // ----- an off-host revoke is idempotent (review F1 of car 85b7b55f) -----
    //
    // A firing that DELETED the old token and then lost its record to a
    // jobs-API blip must still finish: its retry finds the name the
    // scope gave absent from the ledger, after this packet's install, and
    // records the revoke rather than refusing.

    fn off_host_phases() -> Vec<(&'static str, &'static str, JsonValue)> {
        vec![
            ("scope", "completed", off_host_scope_metadata(OLD_NAME)),
            ("issue", "ready", json!({})),
            ("install", "pending", json!({})),
            ("verify", "pending", json!({})),
            ("delivered", "pending", json!({})),
            ("revoke", "pending", json!({})),
        ]
    }

    /// The scope firing, then the host's delivery of what it installed.
    async fn scoped_and_delivered(
        issuer: &Arc<FakeIssuer>,
        secrets: &Arc<FakeSecrets>,
        api: &StubApi,
    ) -> Arc<CredentialRotateForgejo> {
        let h = CredentialRotateForgejo::new(api.url.clone(), issuer.clone(), secrets.clone());
        h.invoke(
            &off_host_args(),
            &off_host_ctx("credential-rotation", off_host_scope_metadata(OLD_NAME)),
        )
        .await
        .expect("the scope firing runs issue, install, verify");
        let installed = secrets
            .get("boss", "forge-host-checkout-token", "token")
            .expect("installed");
        api.complete(
            "delivered",
            json!({ "delivered_fingerprint": credential_fingerprint(&installed) }),
        );
        h
    }

    fn delivery_ctx(api: &StubApi) -> InvocationContext {
        off_host_ctx(
            "credential-delivery",
            json!({ "delivered_fingerprint": api.step_meta("delivered")["delivered_fingerprint"] }),
        )
    }

    /// Backlog 0d9a9b86 car 2 (design c55a1862, held findings B4 and B5):
    /// the broker copied the last eight characters of two tokens into
    /// records of its own — the old token's eight (named on the scope
    /// step) into `old_token_resolved`, the revoked event and the revoke
    /// step, and the replacement's eight (recorded by the host on
    /// `delivered`) into the revoked event. Each copy is one more
    /// immutable record holding a piece of a token. Since 2026-12-13 the
    /// scope names the old token by `old_token` alone (design c55a1862
    /// D4), so no record of this rotation carries an eight at all.
    ///
    /// Not only the two whole eights: design c55a1862 D5 refuses ANY run
    /// of four or more characters of a token, so every four-character
    /// window of the full installed value and of the full legacy value
    /// is searched for in every record the broker wrote — step writes,
    /// rotation events, job metadata patches and the job metadata that
    /// results (review b300cd49 F1, car b664c4d9). Both values are
    /// synthetic, chosen so no window is all hex: the fingerprint the
    /// event legitimately carries is hex, and a window it happened to
    /// share would be a false alarm, which the first assertion refuses
    /// before the search runs.
    #[tokio::test]
    async fn the_broker_copies_no_token_suffix_into_any_record_it_writes() {
        use boss_testing::credential_runs;

        const INSTALLED: &str = "Zq7VwKx9PmTr3LbYn5HjWqGs";
        const LEGACY: &str = "Nq4tRxJmLgcy7kWv";
        let legacy8 = last_eight(LEGACY);
        let fingerprint = credential_fingerprint(INSTALLED);
        for v in [INSTALLED, LEGACY] {
            assert!(
                credential_runs(v, &fingerprint).is_empty(),
                "fixture {v} shares a window with the fingerprint {fingerprint}: choose another"
            );
        }

        let witness = "delivered_fingerprint";
        let delivered = json!({ "delivered_fingerprint": fingerprint });
        let issuer = FakeIssuer::with_tokens(vec![
            tok(7, "push-20260818", legacy8),
            tok(8, "boss-gcp", "c0nduct0"),
        ]);
        issuer
            .values
            .lock()
            .unwrap()
            .insert("push-20260818".into(), LEGACY.into());
        *issuer.next_value.lock().unwrap() = Some(INSTALLED.into());
        let secrets = Arc::new(FakeSecrets::default());
        let api = stub_api(vec![
            ("scope", "completed", off_host_scope_metadata(OLD_NAME)),
            ("issue", "ready", json!({})),
            ("install", "pending", json!({})),
            ("verify", "pending", json!({})),
            ("delivered", "pending", json!({})),
            ("revoke", "pending", json!({})),
        ])
        .await;
        let h = CredentialRotateForgejo::new(api.url.clone(), issuer.clone(), secrets.clone());
        h.invoke(
            &off_host_args(),
            &off_host_ctx("credential-rotation", off_host_scope_metadata(OLD_NAME)),
        )
        .await
        .expect("the scope firing runs issue, install, verify");
        assert_eq!(
            secrets.get("boss", "forge-host-checkout-token", "token"),
            Some(INSTALLED.to_string()),
            "{witness}: the synthetic value is the one installed"
        );
        api.complete("delivered", delivered.clone());
        h.invoke(
            &off_host_args(),
            &off_host_ctx("credential-delivery", delivered),
        )
        .await
        .expect("the delivery firing revokes");
        assert!(
            !still_listed(&issuer, "push-20260818"),
            "{witness}: the revoke ran"
        );

        // The search below runs over every record exactly as written.
        let job_patches = api.job_patches.lock().unwrap().clone();
        let job_meta = JsonValue::Object(api.job_meta.lock().unwrap().clone());
        let written = json!({
            "steps": api.captured.lock().unwrap().clone(),
            "events": api.rotations.lock().unwrap().clone(),
            "job_patches": job_patches,
            "job_meta": job_meta,
        })
        .to_string();
        // Not vacuous: the records are there to search, and the search
        // finds a fragment when one is planted.
        assert!(written.contains("push-20260818"), "{witness}: {written}");
        assert_eq!(
            credential_runs(INSTALLED, &format!("{written} …{}", &INSTALLED[9..13])),
            [&INSTALLED[9..13]],
            "{witness}: the control finds a planted four-character fragment"
        );
        for v in [INSTALLED, LEGACY] {
            let runs = credential_runs(v, &written);
            assert!(
                runs.is_empty(),
                "{witness}: a record the broker wrote carries {runs:?} of {v}: {written}"
            );
        }

        let revoked: Vec<JsonValue> = api
            .rotations
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _)| p == "forge-host-checkout-token/revoked")
            .map(|(_, b)| b.clone())
            .collect();
        assert_eq!(revoked.len(), 1, "{witness}: {revoked:?}");
        assert_eq!(revoked[0]["old_token"], "push-20260818");
        assert_eq!(revoked[0]["old_token_id"], 7);
        // The installed value is named by its fingerprint, and the
        // record says what attestation the host gave for it (review
        // b300cd49 F2).
        assert_eq!(
            revoked[0]["installed_fingerprint"], fingerprint,
            "{witness}: {revoked:?}"
        );
        assert_eq!(
            revoked[0]["delivery_witness"], witness,
            "{witness}: {revoked:?}"
        );
        assert!(
            revoked[0].get("delivered_fingerprint").is_none(),
            "{witness}: {revoked:?}"
        );
    }

    #[tokio::test]
    async fn a_revoke_retried_after_the_forge_delete_lands_its_event_and_its_step() {
        // Each place a jobs-API blip can fall AFTER the forge DELETE: the
        // rotation door's `revoked` record, and the revoke step's
        // completion.
        for blip in ["forge-host-checkout-token/revoked", "step-revoke"] {
            let issuer = leaked_ledger();
            let secrets = Arc::new(FakeSecrets::default());
            let api = stub_api(off_host_phases()).await;
            let h = scoped_and_delivered(&issuer, &secrets, &api).await;

            api.fail_once(blip);
            let err = h
                .invoke(&off_host_args(), &delivery_ctx(&api))
                .await
                .expect_err("the blip fails this firing");
            assert!(!err.is_permanent(), "{blip}: a blip is retryable: {err:?}");
            assert!(
                !still_listed(&issuer, "push-20260818"),
                "{blip}: the forge DELETE ran before the blip"
            );
            assert_ne!(api.status("revoke"), "completed", "{blip}");

            // The retry — JetStream redelivers the same event.
            h.invoke(&off_host_args(), &delivery_ctx(&api))
                .await
                .unwrap_or_else(|e| {
                    panic!(
                        "{blip}: the retry finds the token already gone and records it, \
                         rather than refusing a name the ledger no longer lists: {e:?}"
                    )
                });
            assert_eq!(api.status("revoke"), "completed", "{blip}: the step lands");
            // The retry finds the name absent, and a name the ledger no
            // longer lists is not one it vouches for: the record points at
            // the field, as a mount retry's does (backlog f63545d4).
            let revoke = api.step_meta("revoke");
            assert!(
                revoke["revoked"]
                    .as_str()
                    .is_some_and(|s| s.contains("the token the scope step's old_token names")),
                "{blip}: {revoke}"
            );
            let revoked: Vec<JsonValue> = api
                .rotations
                .lock()
                .unwrap()
                .iter()
                .filter(|(p, _)| p == "forge-host-checkout-token/revoked")
                .map(|(_, b)| b.clone())
                .collect();
            assert!(!revoked.is_empty(), "{blip}: the event lands");
            assert!(
                revoked.iter().all(|b| (b["old_token"] == "push-20260818"
                    || b["old_token"].is_null())
                    && b["old_token_named_by"] == "old_token"),
                "{blip}: {revoked:?}"
            );
            assert!(
                still_listed(&issuer, NEW_NAME),
                "{blip}: the replacement survives"
            );
            assert!(
                still_listed(&issuer, "boss-gcp"),
                "{blip}: nothing else goes"
            );
        }
    }

    #[tokio::test]
    async fn a_redelivered_finished_off_host_rotation_is_a_no_op() {
        let issuer = leaked_ledger();
        let secrets = Arc::new(FakeSecrets::default());
        let api = stub_api(off_host_phases()).await;
        let h = scoped_and_delivered(&issuer, &secrets, &api).await;
        h.invoke(&off_host_args(), &delivery_ctx(&api))
            .await
            .expect("the delivery firing revokes");
        assert_eq!(api.status("revoke"), "completed");

        let (steps, events, patches, mints) = (
            api.captured.lock().unwrap().len(),
            api.rotations.lock().unwrap().len(),
            api.job_patches.lock().unwrap().len(),
            issuer.minted.lock().unwrap().len(),
        );
        // Both triggers redelivered after the rotation finished.
        for ctx in [
            off_host_ctx("credential-rotation", off_host_scope_metadata(OLD_NAME)),
            delivery_ctx(&api),
        ] {
            h.invoke(&off_host_args(), &ctx).await.unwrap_or_else(|e| {
                panic!(
                    "{}: a finished rotation redelivered is a no-op, not a refusal: {e:?}",
                    ctx.triggering_topic
                )
            });
        }
        assert_eq!(api.captured.lock().unwrap().len(), steps, "no step write");
        assert_eq!(api.rotations.lock().unwrap().len(), events, "no event");
        assert_eq!(
            api.job_patches.lock().unwrap().len(),
            patches,
            "no annotation"
        );
        assert_eq!(issuer.minted.lock().unwrap().len(), mints, "no mint");
    }

    // ----- the old token is the one a person signed for, by name AND id
    // (reviews 5ce5f8e6, 0cef6f4f and f528ca36 of car 2111f159; design
    // aa8eea32, David 2026-12-14) -----
    //
    // The forge may give a name to another token once the first is gone.
    // Each firing resolved the name afresh, so one scope could delete two
    // tokens; then the broker saved the id itself, and whoever wrote that
    // save first chose the token. Now the signed scope step says both.

    /// The forge now lists `name` as a different token, `id`.
    fn reissue(issuer: &FakeIssuer, name: &str, id: i64) {
        let mut tokens = issuer.tokens.lock().unwrap();
        tokens.retain(|t| t.name != name);
        tokens.push(tok(id, name, "re1ssued"));
    }

    fn deletes(issuer: &FakeIssuer) -> Vec<i64> {
        issuer.deleted.lock().unwrap().clone()
    }

    #[tokio::test]
    async fn a_name_reissued_before_the_delivery_is_not_revoked_under_the_earlier_scope() {
        let issuer = leaked_ledger();
        let secrets = Arc::new(FakeSecrets::default());
        let api = stub_api(off_host_phases()).await;
        let h = scoped_and_delivered(&issuer, &secrets, &api).await;
        reissue(&issuer, OLD_NAME, 200);

        let err = h
            .invoke(&off_host_args(), &delivery_ctx(&api))
            .await
            .expect_err("the name now means a token nobody scoped");
        assert!(err.is_permanent(), "{err:?}");
        for said in ["id 7", "id 200"] {
            assert!(err.to_string().contains(said), "{said}: {err}");
        }
        assert_eq!(deletes(&issuer), Vec::<i64>::new(), "no DELETE at all");
        assert!(still_listed(&issuer, OLD_NAME), "the later token lives");
        assert_eq!(revoked_events(&api), 0);
        assert_ne!(api.status("revoke"), "completed");
    }

    #[tokio::test]
    async fn a_name_reissued_after_the_delete_is_not_revoked_by_the_retry() {
        for blip in ["forge-host-checkout-token/revoked", "step-revoke"] {
            let issuer = leaked_ledger();
            let secrets = Arc::new(FakeSecrets::default());
            let api = stub_api(off_host_phases()).await;
            let h = scoped_and_delivered(&issuer, &secrets, &api).await;
            api.fail_once(blip);
            h.invoke(&off_host_args(), &delivery_ctx(&api))
                .await
                .expect_err("the blip fails the firing that deleted");
            assert_eq!(deletes(&issuer), vec![7], "{blip}");
            reissue(&issuer, OLD_NAME, 200);

            let err = h
                .invoke(&off_host_args(), &delivery_ctx(&api))
                .await
                .expect_err("the retry finds another token under the name");
            assert!(err.is_permanent(), "{blip}: {err:?}");
            assert_eq!(deletes(&issuer), vec![7], "{blip}: the count stands");
            assert!(still_listed(&issuer, OLD_NAME), "{blip}");
        }
    }

    #[tokio::test]
    async fn a_name_reissued_between_attempts_is_not_taken_up_before_the_install() {
        let issuer = FakeIssuer::with_tokens(vec![tok(7, "the-old-write-token", "deadbeef")]);
        let api = stub_api(scoped(scope_metadata(Some("the-old-write-token")))).await;
        let h = CredentialRotateForgejo::new(
            api.url.clone(),
            issuer.clone(),
            Arc::new(FakeSecrets::default()),
        );
        let ctx = scope_done_ctx(Some("the-old-write-token"));
        api.fail_once("boss-dev-forge-token/minted");
        h.invoke(&rotation_args(), &ctx)
            .await
            .expect_err("dies between the mint and the install");
        reissue(&issuer, "the-old-write-token", 200);

        let err = h
            .invoke(&rotation_args(), &ctx)
            .await
            .expect_err("the scope signed for id 7");
        assert!(err.is_permanent(), "{err:?}");
        assert_eq!(deletes(&issuer), Vec::<i64>::new());
        assert!(still_listed(&issuer, "the-old-write-token"));
        assert_eq!(issuer.minted.lock().unwrap().len(), 1, "no second mint");
    }

    /// The listing taken right before the DELETE is judged too: a name the
    /// forge reissues while the firing is proving its replacement.
    #[tokio::test]
    async fn a_name_reissued_within_the_firing_is_not_deleted() {
        struct ReissuesDuringTheProof(Arc<FakeIssuer>);
        #[async_trait]
        impl ForgeTokenIssuer for ReissuesDuringTheProof {
            async fn list_tokens(&self, u: &str) -> Result<Vec<TokenInfo>, String> {
                self.0.list_tokens(u).await
            }
            async fn create_token(
                &self,
                u: &str,
                n: &str,
                s: &[String],
            ) -> Result<MintedToken, String> {
                self.0.create_token(u, n, s).await
            }
            async fn delete_token(&self, u: &str, t: i64) -> Result<bool, String> {
                self.0.delete_token(u, t).await
            }
            async fn repo_readable_with(&self, t: &str, r: &str) -> Result<bool, String> {
                reissue(&self.0, "the-old-write-token", 200);
                self.0.repo_readable_with(t, r).await
            }
            async fn registry_push_accepted_with(
                &self,
                u: &str,
                t: &str,
                i: &str,
            ) -> Result<bool, String> {
                self.0.registry_push_accepted_with(u, t, i).await
            }
        }
        let issuer = FakeIssuer::with_tokens(vec![tok(7, "the-old-write-token", "deadbeef")]);
        let api = stub_api(scoped(scope_metadata(Some("the-old-write-token")))).await;
        let err = CredentialRotateForgejo::new(
            api.url.clone(),
            Arc::new(ReissuesDuringTheProof(issuer.clone())),
            Arc::new(FakeSecrets::default()),
        )
        .invoke(
            &rotation_args(),
            &scope_done_ctx(Some("the-old-write-token")),
        )
        .await
        .expect_err("the name changed hands after the first listing");
        assert!(err.is_permanent(), "{err:?}");
        assert_eq!(deletes(&issuer), Vec::<i64>::new());
        assert!(still_listed(&issuer, "the-old-write-token"));
        assert_eq!(revoked_events(&api), 0);
    }

    /// A finished rotation is finished: a redelivered event reads the
    /// completed revoke step and touches neither the forge nor the packet,
    /// whatever the forge calls by the old name now.
    #[tokio::test]
    async fn a_completed_revoke_ends_the_rotation_for_every_redelivery() {
        let issuer = leaked_ledger();
        let secrets = Arc::new(FakeSecrets::default());
        let api = stub_api(off_host_phases()).await;
        let h = scoped_and_delivered(&issuer, &secrets, &api).await;
        h.invoke(&off_host_args(), &delivery_ctx(&api))
            .await
            .expect("the delivery firing revokes");
        assert_eq!(api.status("revoke"), "completed");
        assert_eq!(deletes(&issuer), vec![7]);
        reissue(&issuer, OLD_NAME, 200);
        let (writes, proofs) = (
            api.captured.lock().unwrap().len(),
            issuer.proofs.lock().unwrap().len(),
        );

        for ctx in [
            off_host_ctx("credential-rotation", off_host_scope_metadata(OLD_NAME)),
            delivery_ctx(&api),
        ] {
            h.invoke(&off_host_args(), &ctx)
                .await
                .expect("a no-op, not a refusal");
        }
        assert_eq!(deletes(&issuer), vec![7], "the deletion count stands");
        assert!(still_listed(&issuer, OLD_NAME));
        assert_eq!(api.captured.lock().unwrap().len(), writes);
        assert_eq!(issuer.proofs.lock().unwrap().len(), proofs);
        assert_eq!(revoked_events(&api), 1);
    }

    /// One half of the naming is no naming: the name alone is every packet
    /// opened under live v11 or before, whose scope step has no id field. It
    /// is refused before the forge or the Secret is read, on the scope
    /// firing before any mint, and on the delivery firing of a rotation some
    /// earlier broker minted on the name.
    #[tokio::test]
    async fn a_scope_that_names_half_the_old_token_mints_and_revokes_nothing() {
        for (case, given, absent) in [
            ("opened under v11", "old_token", "old_token_id"),
            ("an id alone", "old_token_id", "old_token"),
        ] {
            for left in [json!(null), json!(""), json!("  ")] {
                let mut scope = off_host_scope_metadata(OLD_NAME);
                scope[absent] = left;
                let issuer = leaked_ledger();
                let secrets = Arc::new(FakeSecrets::default());
                let api = stub_api(with_scope(OFF_HOST_PHASES, scope.clone())).await;
                let h =
                    CredentialRotateForgejo::new(api.url.clone(), issuer.clone(), secrets.clone());
                let err = h
                    .invoke(
                        &off_host_args(),
                        &off_host_ctx("credential-rotation", scope.clone()),
                    )
                    .await
                    .expect_err(case);
                assert!(err.is_permanent(), "{case}: {err:?}");
                let said = err.to_string();
                for s in [
                    given,
                    absent,
                    "v11",
                    "abandoned",
                    "mints and revokes nothing",
                ] {
                    assert!(said.contains(s), "{case}: says {s}: {said}");
                }
                assert!(issuer.minted.lock().unwrap().is_empty(), "{case}");
                assert!(secrets.map.lock().unwrap().is_empty(), "{case}");
                assert!(api.rotations.lock().unwrap().is_empty(), "{case}");
                assert!(api.captured.lock().unwrap().is_empty(), "{case}");
                assert!(api.job_patches.lock().unwrap().is_empty(), "{case}");

                // Minted and delivered on the name, as the broker on main
                // would leave it: not revoked on the name.
                let api = stub_api(off_host_phases()).await;
                let h = scoped_and_delivered(&issuer, &secrets, &api).await;
                api.steps.lock().unwrap()[0].2 = scope;
                let err = h
                    .invoke(&off_host_args(), &delivery_ctx(&api))
                    .await
                    .expect_err(case);
                assert!(err.is_permanent(), "{case}: {err:?}");
                assert_eq!(deletes(&issuer), Vec::<i64>::new(), "{case}");
                assert_eq!(revoked_events(&api), 0, "{case}");
            }
        }
    }

    /// Both halves given, and not one live token: another token's id beside
    /// the name, another token's name beside the id, an id nobody lists, a
    /// name nobody lists, and text that is no id. All before the mint.
    #[tokio::test]
    async fn a_name_and_an_id_that_are_not_one_live_token_mint_nothing() {
        for (name, id, says) in [
            (OLD_NAME, json!("8"), "lists id 8 as boss-gcp"),
            ("boss-gcp", json!("7"), "lists id 7 as push-20260818"),
            (OLD_NAME, json!("999"), "under id 7, not the signed id 999"),
            ("no-such-token", json!("7"), "lists id 7 as push-20260818"),
            ("no-such-token", json!("999"), "does not hold"),
            (OLD_NAME, json!("seven"), "not a token's numeric id"),
            (OLD_NAME, json!("+7"), "not a token's numeric id"),
            (OLD_NAME, json!("-7"), "not a token's numeric id"),
            (OLD_NAME, json!("0"), "not a token's numeric id"),
            (OLD_NAME, json!("7.0"), "not a token's numeric id"),
            (OLD_NAME, json!("7 8"), "not a token's numeric id"),
            (OLD_NAME, json!(["7"]), "not a token's numeric id"),
            (
                OLD_NAME,
                json!("99999999999999999999999"),
                "not a token's numeric id",
            ),
        ] {
            let at = format!("{name} {id}");
            let mut scope = off_host_scope_metadata(name);
            scope["old_token_id"] = id;
            let issuer = leaked_ledger();
            let secrets = Arc::new(FakeSecrets::default());
            let api = stub_api(with_scope(OFF_HOST_PHASES, scope.clone())).await;
            let err =
                CredentialRotateForgejo::new(api.url.clone(), issuer.clone(), secrets.clone())
                    .invoke(
                        &off_host_args(),
                        &off_host_ctx("credential-rotation", scope),
                    )
                    .await
                    .expect_err(&at);
            assert!(err.is_permanent(), "{at}: {err:?}");
            assert!(err.to_string().contains(says), "{at}: {err}");
            assert!(issuer.minted.lock().unwrap().is_empty(), "{at}");
            assert_eq!(deletes(&issuer), Vec::<i64>::new(), "{at}");
            assert!(secrets.map.lock().unwrap().is_empty(), "{at}");
            assert!(api.rotations.lock().unwrap().is_empty(), "{at}");
            assert!(api.captured.lock().unwrap().is_empty(), "{at}");
        }
    }

    /// Reviews 0cef6f4f and f528ca36: an id put on the packet by someone
    /// else. The broker saves none and reads none, so a forged one steers
    /// nothing: the honest rotation runs to its end and deletes the signed
    /// token alone. The same for an event that names another token than the
    /// step it says was completed.
    #[tokio::test]
    async fn a_forged_id_beside_the_signed_one_changes_nothing() {
        for forged in [json!(8), json!(200), json!("8"), json!(null)] {
            let issuer = leaked_ledger();
            let secrets = Arc::new(FakeSecrets::default());
            let api = stub_api(off_host_phases()).await;
            api.an_editor_writes_old_token_id(PACKET, forged.clone())
                .await;
            let written = api.job_patches.lock().unwrap().len();

            let h = CredentialRotateForgejo::new(api.url.clone(), issuer.clone(), secrets.clone());
            let mut said_by_the_event = off_host_scope_metadata("boss-gcp");
            said_by_the_event["old_token_id"] = json!("8");
            h.invoke(
                &off_host_args(),
                &off_host_ctx("credential-rotation", said_by_the_event),
            )
            .await
            .unwrap_or_else(|e| panic!("{forged}: the scope step is honest: {e:?}"));
            let installed = secrets
                .get("boss", "forge-host-checkout-token", "token")
                .expect("installed");
            api.complete(
                "delivered",
                json!({ "delivered_fingerprint": credential_fingerprint(&installed) }),
            );
            api.an_editor_writes_old_token_id(PACKET, forged.clone())
                .await;
            h.invoke(&off_host_args(), &delivery_ctx(&api))
                .await
                .unwrap_or_else(|e| panic!("{forged}: {e:?}"));

            assert_eq!(deletes(&issuer), vec![7], "{forged}: the signed token");
            assert!(still_listed(&issuer, "boss-gcp"), "{forged}");
            assert_eq!(api.status("revoke"), "completed", "{forged}");
            let saved = api.job_patches.lock().unwrap()[written..]
                .iter()
                .filter(|(_, body)| body.get("old_token_id").is_some())
                .count();
            assert_eq!(saved, 1, "{forged}: the editor's second write, no other");
        }
    }

    /// Run 8f7b8bf6's case, which deleted token 200 at fd639709: an id
    /// forged before the broker read the packet, the name reissued to that
    /// id, then the scope firing replayed and the delivery fired. On this
    /// packet before its mint, after it, and after the DELETE.
    #[tokio::test]
    async fn a_forged_id_and_a_reissued_name_that_agree_revoke_nothing() {
        for when in ["before the mint", "after the mint", "after the delete"] {
            let issuer = leaked_ledger();
            let secrets = Arc::new(FakeSecrets::default());
            let api = stub_api(off_host_phases()).await;
            api.an_editor_writes_old_token_id(PACKET, json!(200)).await;
            let (mut minted, mut deleted) = (0, Vec::new());
            if when != "before the mint" {
                let h = scoped_and_delivered(&issuer, &secrets, &api).await;
                minted = 1;
                if when == "after the delete" {
                    api.fail_once("forge-host-checkout-token/revoked");
                    h.invoke(&off_host_args(), &delivery_ctx(&api))
                        .await
                        .expect_err("the blip fails the firing that deleted");
                    deleted.push(7);
                }
            }
            reissue(&issuer, OLD_NAME, 200);

            let h = CredentialRotateForgejo::new(api.url.clone(), issuer.clone(), secrets.clone());
            let scope = off_host_ctx("credential-rotation", off_host_scope_metadata(OLD_NAME));
            for ctx in [scope, delivery_ctx(&api)] {
                let at = format!("{when}, {}", ctx.triggering_topic);
                let err = h.invoke(&off_host_args(), &ctx).await.expect_err(&at);
                assert!(err.is_permanent(), "{at}: {err:?}");
                assert_eq!(deletes(&issuer), deleted, "{at}: no further DELETE");
                assert!(still_listed(&issuer, OLD_NAME), "{at}");
                assert_eq!(issuer.minted.lock().unwrap().len(), minted, "{at}");
                assert_eq!(revoked_events(&api), 0, "{at}");
                assert_ne!(api.status("revoke"), "completed", "{at}");
            }
        }
    }

    /// A scope firing replayed after the mint, with nothing else moved,
    /// converges on the signed token: no second mint, and a mount
    /// credential's revoke deletes id 7 once.
    #[tokio::test]
    async fn a_replayed_scope_firing_revokes_the_signed_id_once() {
        let issuer = FakeIssuer::with_tokens(vec![
            tok(7, "the-old-write-token", "deadbeef"),
            tok(8, "another", "0ther000"),
        ]);
        let api = stub_api(scoped(scope_metadata(Some("the-old-write-token")))).await;
        let h = CredentialRotateForgejo::new(
            api.url.clone(),
            issuer.clone(),
            Arc::new(FakeSecrets::default()),
        );
        let ctx = scope_done_ctx(Some("the-old-write-token"));
        api.fail_once("boss-dev-forge-token/verified");
        h.invoke(&rotation_args(), &ctx)
            .await
            .expect_err("dies after the install, before the revoke");
        assert_eq!(deletes(&issuer), Vec::<i64>::new());
        for _ in 0..2 {
            h.invoke(&rotation_args(), &ctx).await.expect("the replay");
            assert_eq!(deletes(&issuer), vec![7]);
        }
        assert_eq!(issuer.minted.lock().unwrap().len(), 1);
        assert!(still_listed(&issuer, "another"));
    }

    /// The naming is believed as a signed record only: a scope step no
    /// passkey completed (`human_only` is what demands one), or one not
    /// completed at all, names nothing to a broker.
    #[tokio::test]
    async fn a_scope_step_no_one_signed_mints_and_revokes_nothing() {
        for (case, human_only, status) in [
            ("no declaration", json!(null), "completed"),
            ("declared false", json!(false), "completed"),
            ("still open", json!(true), "active"),
        ] {
            let mut scope = off_host_scope_metadata(OLD_NAME);
            scope["human_only"] = human_only;
            let mut rows = off_host_phases();
            rows[0] = ("scope", status, scope.clone());
            let issuer = leaked_ledger();
            let api = stub_api(rows).await;
            let err = CredentialRotateForgejo::new(
                api.url.clone(),
                issuer.clone(),
                Arc::new(FakeSecrets::default()),
            )
            .invoke(
                &off_host_args(),
                &off_host_ctx("credential-rotation", scope),
            )
            .await
            .expect_err(case);
            assert!(err.is_permanent(), "{case}: {err:?}");
            assert!(issuer.minted.lock().unwrap().is_empty(), "{case}");
            assert_eq!(deletes(&issuer), Vec::<i64>::new(), "{case}");
            assert!(api.rotations.lock().unwrap().is_empty(), "{case}");
        }
    }

    /// The revoked events recorded so far.
    fn revoked_events(api: &StubApi) -> usize {
        api.rotations
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _)| p.ends_with("/revoked"))
            .count()
    }

    // ----- round 3 review of 3ee1bb0c (2026-09-26): F1c, F1d -----
    //
    // F1c and F1d live in the adapter's contract with the forge, where the
    // in-memory issuer above cannot see them, so these drive the handler
    // through the REAL `ForgejoAdmin` against a forge stand-in that logs
    // every request as the forge would receive it (`forge_stub`).

    use crate::handlers::credential_issuer::ForgejoAdmin;
    use crate::handlers::forge_stub::{self, StubToken};

    /// The leaked token (oldest) and the conductor's, as the forge holds them.
    fn leaked_on_the_forge() -> Vec<StubToken> {
        vec![
            StubToken::new(7, "push-20260818", "old-value-1eaked01"),
            StubToken::new(8, "boss-gcp", "conductor-c0nduct0"),
        ]
    }

    /// One mount-delivered firing (the whole rotation, revoke included),
    /// the scope naming the old token by these two fields.
    async fn fire_against_forge(
        forge: &forge_stub::ForgeStub,
        old_token: &str,
        old_token_id: &str,
    ) -> (StubApi, Result<(), HandlerError>) {
        let mut scope = scope_metadata(Some(old_token));
        scope["old_token_id"] = json!(old_token_id);
        let api = stub_api(scoped(scope.clone())).await;
        let issuer = ForgejoAdmin::new(forge.url.clone(), "broker-root-stub").unwrap();
        let h =
            CredentialRotateForgejo::new(api.url.clone(), issuer, Arc::new(FakeSecrets::default()));
        let got = h.invoke(&rotation_args(), &scope_done_with(scope)).await;
        (api, got)
    }

    /// The honest rotation of a leak that sits past the first page (F1c):
    /// its name resolves against the WHOLE ledger, and the DELETE names
    /// the token by the number the ledger row carries.
    #[tokio::test]
    async fn a_leak_past_the_first_page_is_resolved_and_deleted_by_its_id() {
        let mut tokens = leaked_on_the_forge();
        tokens.extend(forge_stub::newer_tokens(60));
        let forge = forge_stub::serve(tokens, 50).await;
        let (api, got) = fire_against_forge(&forge, "push-20260818", "7").await;
        got.expect("the leak resolves on page two and is revoked");
        assert!(!forge.listed("push-20260818"), "the leak is revoked");
        assert!(forge.listed("boss-gcp"), "nothing else is");
        assert_eq!(
            forge.deletes(),
            vec!["/api/v1/admin/users/david/tokens/7".to_string()],
            "one DELETE, by the ledger row's numeric id"
        );
        assert_eq!(revoked_events(&api), 1);
        assert_eq!(api.status("revoke"), "completed");
    }

    /// The same path through the scope step's own `old_token`, which is
    /// how it reached the forge on main before this car (the scoper only).
    #[tokio::test]
    async fn a_old_that_is_a_path_never_reaches_a_delete() {
        const PATH: &str = "../../../../repos/david/boss";
        for (old, id) in [
            (PATH, "9"),
            (PATH, "7"),
            ("push-20260818", PATH),
            ("push-20260818", "7?x=1"),
            ("push-20260818", "7#frag"),
            ("push-20260818", "0x7"),
        ] {
            let forge = forge_stub::serve(leaked_on_the_forge(), 50).await;
            let (_api, got) = fire_against_forge(&forge, old, id).await;
            let old = format!("{old} {id}");
            assert!(
                forge.deletes().is_empty(),
                "{old}: no DELETE of any kind: {:?} ({got:?})",
                forge.deletes()
            );
            assert!(forge.listed("push-20260818"), "{old}");
            assert!(forge.listed("boss-gcp"), "{old}");
            // No row answers to both, and this is the first firing: refused,
            // before anything is minted (backlog 95dc0521).
            let err = got.expect_err(&old);
            assert!(err.is_permanent(), "{old}: {err:?}");
            assert_eq!(forge.mints(), 0, "{old}");
        }
    }

    // ----- round 4 of the review of c4cbc6b5 (2026-09-26): backlog
    // 95dc0521, 796d8e64, and the forge_user half of cd2745b2 -----

    /// 95dc0521: the scope's `old_token` names nothing the forge lists — a
    /// typo in the name, a mistyped id. On the FIRST firing that read as
    /// "already absent": the rotation minted, installed, recorded
    /// credential.revoked and completed the revoke step, while the token
    /// the scoper meant stayed live. Nothing of this packet's is minted
    /// yet, so nothing of this packet's can have deleted it: the reference
    /// is refused before the mint.
    #[tokio::test]
    async fn an_old_token_the_forge_does_not_know_is_refused_on_the_first_firing() {
        {
            let typo = "the-old-wrtie-token";
            let mut scope = scope_metadata(Some(typo));
            scope["old_token_id"] = json!("70");
            let issuer = FakeIssuer::with_tokens(vec![tok(7, "the-old-write-token", "deadbeef")]);
            let api = stub_api(scoped(scope.clone())).await;
            let h = CredentialRotateForgejo::new(
                api.url.clone(),
                issuer.clone(),
                Arc::new(FakeSecrets::default()),
            );
            let err = h
                .invoke(&rotation_args(), &scope_done_with(scope))
                .await
                .expect_err(typo);
            assert!(err.is_permanent(), "{typo}: {err:?}");
            assert!(
                err.to_string().contains("by old_token")
                    && err.to_string().contains("the-old-write-token (id 7)"),
                "{typo}: the refusal names the field and the ledger's own names: {err}"
            );
            assert!(
                issuer.minted.lock().unwrap().is_empty(),
                "{typo}: refused before the mint"
            );
            assert!(
                api.rotations.lock().unwrap().is_empty(),
                "{typo}: no event at all"
            );
            assert_ne!(api.status("revoke"), "completed", "{typo}");
            assert!(still_listed(&issuer, "the-old-write-token"), "{typo}");
        }
    }

    /// Backlog f63545d4: each refusal `old_token` can meet, fed what a
    /// person might paste there. The refusal says which field was wrong and
    /// why, names the ledger's own tokens, and repeats nothing typed.
    #[tokio::test]
    async fn a_refused_old_token_is_never_repeated_in_the_refusal() {
        for (case, id, says) in [
            (
                "in no ledger",
                "9",
                vec!["does not hold", "boss-gcp (id 8), push-20260818 (id 7)"],
            ),
            (
                "another token's id",
                "48151623",
                vec!["lists id 48151623 as dr-push"],
            ),
            ("pasted beside no id", " ", vec!["not old_token_id", "v11"]),
            (
                "pasted as the id too",
                PASTED,
                vec!["old_token_id is not a token's numeric id"],
            ),
        ] {
            let mut tokens = leaked_on_the_forge();
            tokens.push(StubToken::new(48151623, "dr-push", "conductor-deadbeef"));
            let forge = forge_stub::serve(tokens, 50).await;
            let (api, got) = fire_against_forge(&forge, PASTED, id).await;
            let err = got.expect_err(case);
            assert!(err.is_permanent(), "{case}: {err:?}");
            let said = format!("{err} {err:?}");
            assert_unechoed(PASTED, &said);
            for s in says.iter().chain(&["old_token"]) {
                assert!(said.contains(s), "{case}: says {s:?}: {said}");
            }
            assert_eq!(forge.mints(), 0, "{case}");
            assert!(forge.deletes().is_empty(), "{case}");
            assert!(api.rotations.lock().unwrap().is_empty(), "{case}");
            assert!(api.captured.lock().unwrap().is_empty(), "{case}");
            assert!(api.job_patches.lock().unwrap().is_empty(), "{case}");
        }
    }

    /// The names a refusal offers are ones the revoke would take, and a
    /// long ledger cannot set the refusal's length.
    #[test]
    fn the_names_a_refusal_offers_are_bounded_and_revocable() {
        let spare = parse_spare("boss-dr-*");
        let mut ledger = vec![tok(1, "mine", "a"), tok(2, "boss-dr-1", "b")];
        assert_eq!(names_on_offer(&ledger, "mine", &spare), "none");
        ledger.extend((3..=14).map(|i| tok(i, &format!("t{i}"), "c")));
        assert_eq!(
            names_on_offer(&ledger, "mine", &spare),
            "t3 (id 3), t4 (id 4), t5 (id 5), t6 (id 6), t7 (id 7), t8 (id 8), t9 (id 9), \
             t10 (id 10), t11 (id 11), t12 (id 12) and 2 more"
        );
    }

    /// Backlog f63545d4, the record rather than the refusal: with this
    /// packet's replacement installed, an `old_token` the ledger does not
    /// list is a token already revoked, and the typed text was copied into
    /// the `revoked` event and the revoke step as that token's name.
    #[tokio::test]
    async fn an_old_token_already_gone_is_recorded_without_repeating_it() {
        let issuer = FakeIssuer::with_tokens(vec![tok(7, "the-old-write-token", "deadbeef")]);
        let secrets = Arc::new(FakeSecrets::default());
        let first = stub_api(scoped(scope_metadata(Some("the-old-write-token")))).await;
        CredentialRotateForgejo::new(first.url.clone(), issuer.clone(), secrets.clone())
            .invoke(
                &rotation_args(),
                &scope_done_ctx(Some("the-old-write-token")),
            )
            .await
            .expect("installs this packet's replacement");

        let api = stub_api(scoped(scope_metadata(Some(PASTED)))).await;
        CredentialRotateForgejo::new(api.url.clone(), issuer, secrets)
            .invoke(&rotation_args(), &scope_done_ctx(Some(PASTED)))
            .await
            .expect("absent, and the replacement is installed");
        let events = api.rotations.lock().unwrap().clone();
        let written = format!(
            "{:?} {events:?} {:?}",
            api.captured.lock().unwrap(),
            api.job_patches.lock().unwrap()
        );
        assert_unechoed(PASTED, &written);
        let (_, revoked) = events
            .iter()
            .find(|(p, _)| p.ends_with("/revoked"))
            .expect("the event lands");
        assert_eq!(revoked["old_token"], JsonValue::Null);
        assert_eq!(revoked["old_token_id"], 7, "named by the signed id");
        assert_eq!(revoked["old_token_named_by"], "old_token");
        assert_eq!(revoked["deleted_now"], false);
        let said = "the token the scope step's old_token names";
        for text in [
            &revoked["confirmed_dead"],
            &api.step_meta("revoke")["revoked"],
            &api.step_meta("revoke")["confirmed_dead"],
        ] {
            assert!(text.as_str().is_some_and(|t| t.contains(said)), "{text}");
        }
    }

    /// The other half of 95dc0521: absence is still the truth on a replay.
    /// A jobs-API blip after the forge DELETE fails the firing; the
    /// redelivery finds this packet's replacement installed — which only a
    /// firing that found the old token LIVE before it minted can have left
    /// — and the old token gone, and records the revoke.
    #[tokio::test]
    async fn a_revoke_by_name_retried_after_the_forge_delete_lands_its_event_and_its_step() {
        for blip in ["boss-dev-forge-token/revoked", "step-revoke"] {
            let issuer = FakeIssuer::with_tokens(vec![tok(7, "the-old-write-token", "deadbeef")]);
            let api = stub_api(scoped(scope_metadata(Some("the-old-write-token")))).await;
            let h = CredentialRotateForgejo::new(
                api.url.clone(),
                issuer.clone(),
                Arc::new(FakeSecrets::default()),
            );
            let ctx = scope_done_ctx(Some("the-old-write-token"));
            api.fail_once(blip);
            let err = h
                .invoke(&rotation_args(), &ctx)
                .await
                .expect_err("the blip after the delete");
            assert!(!err.is_permanent(), "{blip}: a blip is retryable: {err:?}");
            assert!(
                !still_listed(&issuer, "the-old-write-token"),
                "{blip}: the forge DELETE ran before the blip"
            );
            h.invoke(&rotation_args(), &ctx)
                .await
                .unwrap_or_else(|e| panic!("{blip}: the retry records the absence: {e:?}"));
            assert_eq!(api.status("revoke"), "completed", "{blip}");
            assert!(
                api.step_meta("revoke")["revoked"]
                    .as_str()
                    .is_some_and(|s| s.contains("the token the scope step's old_token names")),
                "{blip}: {}",
                api.step_meta("revoke")
            );
            assert!(revoked_events(&api) >= 1, "{blip}: the event lands");
            assert_eq!(
                issuer.minted.lock().unwrap().len(),
                1,
                "{blip}: the retry converges; it never mints again"
            );
        }
    }

    /// 796d8e64, A1: a forge that answers the DELETE 204 and keeps the
    /// token. The after-DELETE listing is the only thing that can see it;
    /// without that check the rotation records a revoke of a live token.
    #[tokio::test]
    async fn a_delete_the_forge_answers_but_does_not_perform_records_no_revoke() {
        let forge = forge_stub::serve(leaked_on_the_forge(), 50).await;
        forge.state.lock().unwrap().keeps_deleted = true;
        let (api, got) = fire_against_forge(&forge, "push-20260818", "7").await;
        let err = got.expect_err("the token is still listed after its DELETE");
        assert!(
            !err.is_permanent(),
            "a forge that has not caught up: {err:?}"
        );
        assert!(
            err.to_string().contains("still present after delete"),
            "{err}"
        );
        assert_eq!(
            forge.deletes(),
            vec!["/api/v1/admin/users/david/tokens/7".to_string()]
        );
        assert!(forge.listed("push-20260818"), "the old token is live");
        assert_eq!(revoked_events(&api), 0, "no credential.revoked recorded");
        assert_ne!(
            api.status("revoke"),
            "completed",
            "the revoke step stays open"
        );
    }

    /// cd2745b2: the rule's `forge_user` goes into the admin URL path signed
    /// with the broker's root token. A name the forge could not hold is
    /// refused before any call — permanently, because the rule row says the
    /// same thing on every redelivery.
    #[tokio::test]
    async fn a_forge_user_outside_the_forges_grammar_is_refused_before_any_call() {
        let forge = forge_stub::serve(leaked_on_the_forge(), 50).await;
        let api = stub_api(
            PENDING_PHASES
                .iter()
                .map(|(s, st)| (*s, *st, json!({})))
                .collect(),
        )
        .await;
        let h = CredentialRotateForgejo::new(
            api.url.clone(),
            ForgejoAdmin::new(forge.url.clone(), "broker-root-stub").unwrap(),
            Arc::new(FakeSecrets::default()),
        );
        let mut args = rotation_args();
        for (k, v) in args.iter_mut() {
            if k == "forge_user" {
                *v = Value::String("../../../repos/david/boss".into());
            }
        }
        let err = h
            .invoke(&args, &scope_done_ctx(Some("push-20260818")))
            .await
            .expect_err("a forge_user that is a path");
        assert!(err.is_permanent(), "{err:?}");
        assert!(err.to_string().contains("forge_user"), "{err}");
        assert!(
            forge.state.lock().unwrap().requests.is_empty(),
            "no forge request: {:?}",
            forge.state.lock().unwrap().requests
        );
        assert!(api.rotations.lock().unwrap().is_empty());
        assert!(api.captured.lock().unwrap().is_empty());
    }

    // ----- the registry push token (backlog 683d7fe9) -----

    fn registry_args() -> Vec<(String, Value)> {
        [
            ("forge_user", "david"),
            ("secret_namespace", "boss"),
            ("secret_name", "forge-registry-push-token"),
            ("secret_key", "token"),
            ("scopes", "write:package"),
            ("verify_image", "david/boss"),
            ("delivery", "off-host"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), Value::String(v.into())))
        .collect()
    }

    fn registry_scope_ctx(old_token: Option<&str>) -> InvocationContext {
        let mut ctx = scope_done_ctx(old_token);
        ctx.rule_name = "broker-rotates-the-forge-registry-push-token".into();
        ctx.event_payload["subject_id"] = json!("forge-registry-push-token");
        ctx.event_payload["metadata"]["credential"] = json!("forge-registry-push-token");
        ctx
    }

    const REGISTRY_TOKEN: &str = "forge-registry-push-token-7ee101aa";

    const OFF_HOST_PHASES: &[(&str, &str)] = &[
        ("scope", "completed"),
        ("issue", "ready"),
        ("install", "pending"),
        ("verify", "pending"),
        ("delivered", "pending"),
        ("revoke", "pending"),
    ];

    /// The registry kind is the same rotation with ONE thing changed: the
    /// proof. The token is minted with the package scope, proved by a push
    /// the registry accepts as the declared user to the declared image —
    /// never by a repository read, which a package token cannot make —
    /// and, being delivered off-host, nothing is revoked until the forge
    /// host records that it holds the value.
    #[tokio::test]
    async fn a_registry_token_is_proved_by_a_push_and_waits_for_the_hosts_delivery() {
        let issuer = FakeIssuer::with_tokens(vec![tok(7, "image-push-20260812", "0ldpush1")]);
        let secrets = Arc::new(FakeSecrets::default());
        let api = stub_api(with_scope(
            OFF_HOST_PHASES,
            scope_metadata(Some("image-push-20260812")),
        ))
        .await;
        api.about_the_registry_token();
        let h = CredentialRotateForgejo::registry(api.url.clone(), issuer.clone(), secrets.clone());
        assert_eq!(h.name(), "credential.rotate.forgejo-registry");
        h.invoke(
            &registry_args(),
            &registry_scope_ctx(Some("image-push-20260812")),
        )
        .await
        .expect("the scope firing mints, installs and verifies");

        let minted = issuer.minted.lock().unwrap().clone();
        assert_eq!(
            minted,
            vec![(
                REGISTRY_TOKEN.to_string(),
                vec!["write:package".to_string()]
            )]
        );
        assert_eq!(
            *issuer.proofs.lock().unwrap(),
            vec!["push david/boss as david".to_string()],
            "one proof, and it is the push"
        );
        let value = issuer.values.lock().unwrap()[REGISTRY_TOKEN].clone();
        assert_eq!(
            secrets
                .get("boss", "forge-registry-push-token", "token")
                .as_deref(),
            Some(value.as_str())
        );
        assert_eq!(api.status("verify"), "completed");
        assert_eq!(api.step_meta("verify")["method"], "registry-push");
        assert!(
            api.step_meta("verify")["verified"]
                .as_str()
                .unwrap()
                .contains("/v2/david/boss/blobs/uploads/"),
            "{}",
            api.step_meta("verify")
        );
        let events = api.rotations.lock().unwrap().clone();
        let verified = events
            .iter()
            .find(|(p, _)| p == "forge-registry-push-token/verified")
            .expect("a verified event");
        assert_eq!(verified.1["verify_image"], "david/boss");
        assert_eq!(verified.1["method"], "registry-push");
        for (path, body) in &events {
            assert!(
                !body.to_string().contains(&value),
                "secret value leaked into {path}"
            );
        }
        // Off-host: the old push token is still live, the revoke unrecorded.
        assert!(
            issuer.tokens.lock().unwrap().iter().any(|t| t.id == 7),
            "nothing is revoked before the host holds the new value"
        );
        assert_ne!(api.status("revoke"), "completed");

        // The host records delivery of exactly that value: now the revoke.
        api.complete(
            "delivered",
            json!({ "delivered_fingerprint": credential_fingerprint(&value) }),
        );
        let mut delivered = registry_scope_ctx(None);
        delivered.triggering_topic = "step.done.credential-delivery".into();
        delivered.event_payload["kind"] = json!("credential-delivery");
        delivered.event_payload["step_id"] = json!("step-delivered");
        delivered.event_payload["metadata"] =
            json!({ "delivered_fingerprint": credential_fingerprint(&value) });
        h.invoke(&registry_args(), &delivered)
            .await
            .expect("the delivery firing revokes");
        assert!(
            !issuer.tokens.lock().unwrap().iter().any(|t| t.id == 7),
            "the old push token is revoked once the host holds the new one"
        );
        assert_eq!(api.status("revoke"), "completed");
        assert_eq!(
            issuer.minted.lock().unwrap().len(),
            1,
            "a delivery never mints"
        );
    }

    /// A token the registry will not push with is not proven: `verified`
    /// is never recorded and the old token stays.
    #[tokio::test]
    async fn a_registry_that_refuses_the_push_stops_before_verified() {
        let issuer = FakeIssuer::with_tokens(vec![tok(7, "image-push-20260812", "0ldpush1")]);
        *issuer.registry_refuses.lock().unwrap() = true;
        let secrets = Arc::new(FakeSecrets::default());
        let api = stub_api(
            OFF_HOST_PHASES
                .iter()
                .map(|(slug, status)| (*slug, *status, json!({ "kept": "yes" })))
                .collect(),
        )
        .await;
        api.about_the_registry_token();
        let (jobs_url, captured, rotations) = (api.url, api.captured, api.rotations);
        let h = CredentialRotateForgejo::registry(jobs_url, issuer.clone(), secrets);
        let err = h
            .invoke(
                &registry_args(),
                &registry_scope_ctx(Some("image-push-20260812")),
            )
            .await
            .expect_err("an unproven token is an error");
        match err {
            HandlerError::Downstream(why) => {
                assert!(
                    why.contains("the registry refused a push to david/boss"),
                    "{why}"
                )
            }
            other => panic!("expected a retryable refusal, got {other:?}"),
        }
        assert!(issuer.tokens.lock().unwrap().iter().any(|t| t.id == 7));
        assert!(captured.lock().unwrap().is_empty(), "no step was completed");
        let order: Vec<String> = rotations
            .lock()
            .unwrap()
            .iter()
            .map(|(p, _)| p.clone())
            .collect();
        assert_eq!(
            order,
            vec![
                "forge-registry-push-token/minted",
                "forge-registry-push-token/installed",
            ]
        );
    }

    /// The proof belongs to the handler, not the rule: a registry rule
    /// that names only `verify_repo` is an authoring fault, and an image
    /// outside the grammar is refused before anything is minted.
    #[tokio::test]
    async fn a_registry_rule_must_name_an_image_the_registry_could_hold() {
        for (image, want) in [
            (None, "verify_image"),
            (Some("david/../../api/v1/user"), "verify_image"),
        ] {
            let issuer = FakeIssuer::with_tokens(vec![]);
            let (jobs_url, _captured, rotations) = stub_jobs_api(OFF_HOST_PHASES).await;
            let h = CredentialRotateForgejo::registry(
                jobs_url,
                issuer.clone(),
                Arc::new(FakeSecrets::default()),
            );
            let mut args: Vec<(String, Value)> = registry_args()
                .into_iter()
                .filter(|(k, _)| k != "verify_image")
                .collect();
            args.push(("verify_repo".into(), Value::String("david/boss".into())));
            if let Some(image) = image {
                args.push(("verify_image".into(), Value::String(image.into())));
            }
            let err = h
                .invoke(&args, &registry_scope_ctx(None))
                .await
                .expect_err("refused");
            assert!(format!("{err:?}").contains(want), "{image:?}: {err:?}");
            assert!(issuer.minted.lock().unwrap().is_empty(), "nothing minted");
            assert!(issuer.proofs.lock().unwrap().is_empty());
            assert!(rotations.lock().unwrap().is_empty());
        }
    }

    /// The repository kind is untouched: it still proves by a repo read
    /// and never asks the registry.
    #[tokio::test]
    async fn the_repository_kind_still_proves_by_a_repository_read() {
        let issuer = FakeIssuer::with_tokens(vec![]);
        let (jobs_url, _captured, _rotations) = stub_jobs_api(PENDING_PHASES).await;
        let h = CredentialRotateForgejo::new(
            jobs_url,
            issuer.clone(),
            Arc::new(FakeSecrets::default()),
        );
        assert_eq!(h.name(), "credential.rotate.forgejo");
        h.invoke(&rotation_args(), &scope_done_ctx(None))
            .await
            .expect("rotation");
        assert_eq!(
            *issuer.proofs.lock().unwrap(),
            vec!["repo david/boss".to_string()]
        );
    }

    #[tokio::test]
    async fn missing_declaration_arg_is_reported() {
        let issuer = FakeIssuer::with_tokens(vec![]);
        let secrets = Arc::new(FakeSecrets::default());
        let h = CredentialRotateForgejo::new("http://127.0.0.1:1", issuer, secrets);
        let mut args = rotation_args();
        args.retain(|(k, _)| k != "verify_repo");
        let err = h
            .invoke(&args, &scope_done_ctx(None))
            .await
            .expect_err("missing arg");
        assert!(matches!(err, HandlerError::MissingArg(_)));
    }

    // ----- the verify method matches the workflow (backlog 1c05c1b2) -----

    /// The `method` values a `rotate-a-credential` verify step can
    /// COMPLETE with: the row's own `field_type`, read from the tree file
    /// the registry publishes. Completion validates against it; the
    /// metadata merge before it does not, so a value outside it is
    /// stored, the completion is refused 400, and the rotation dead-
    /// letters at verify after the token has already been proven.
    fn declared_verify_methods() -> Vec<String> {
        let path =
            boss_testing::repo_root().join("infra/platform/workflows/rotate-a-credential.toml");
        let raw =
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let doc: toml::Value = toml::from_str(&raw).expect("the row parses");
        let verify = doc["workflow"][0]["step"]
            .as_array()
            .expect("the row declares steps")
            .iter()
            .find(|s| s["title"].as_str() == Some("verify"))
            .expect("the row declares a verify step");
        let method = verify["fields"]
            .as_array()
            .expect("verify declares fields")
            .iter()
            .find(|f| f["name"].as_str() == Some("method"))
            .expect("verify declares a method field");
        method["field_type"]
            .as_str()
            .expect("method has a field_type")
            .split('|')
            .map(str::to_string)
            .collect()
    }

    /// Check every typed label against the authored field and both wire
    /// forms: event JSON and the string written to step metadata.
    #[test]
    fn typed_verify_methods_match_the_workflow_row_and_wire_payloads() {
        let mut declared = declared_verify_methods();
        declared.sort();
        let mut typed: Vec<_> = VerifyMethod::ALL
            .iter()
            .map(|method| {
                let label = method.as_str();
                assert_eq!(
                    verification_event(*method, json!({"checked": true})),
                    json!({"checked": true, "method": label})
                );
                assert_eq!(
                    verify_fields("evidence".into(), *method),
                    [("verified", "evidence".into()), ("method", label.into())]
                );
                label
            })
            .collect();
        typed.sort_unstable();
        assert_eq!(typed, declared);
        assert_eq!(Proof::RepoRead.method().as_str(), "api");
        assert_eq!(Proof::RegistryPush.method().as_str(), "registry-push");
    }
}
