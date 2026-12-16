//! `credential.rotate.lifecycle-observer` — the credential broker mints a
//! lifecycle observer's FIRST credential (design 38d4db5b Q1, answered as
//! proposed by David 2026-12-08 14:47Z; design 89530c55; backlog
//! 7bfa8db1).
//!
//! WHAT IT MINTS. The jobs API knows a lifecycle observer by a credential
//! it PRESENTS in `x-boss-observer-credential`, resolved by the observer
//! credential door (`boss_jobs::observer_credential`) against a directory
//! of slot files, `<adapter>.current|next|previous` — the mount of ONE
//! Secret, which only this handler writes. The value has no issuer
//! outside the estate: 32 random bytes, base64url, minted here (the ops
//! runner's [`fresh_value`]). So the issuer is this process, and the
//! verification is made by EFFECT through the door itself — `GET
//! /api/jobs/observer-credential` presenting the value answers which
//! adapter and slot the jobs API resolves it to, never the value.
//!
//! THE FIRST CREDENTIAL ONLY. On an adapter whose slots have never held
//! a value, the scope step's firing writes the value straight into
//! `<adapter>.current` (nothing presents anything yet, so there is no
//! reader between values to stage `next` for), with its provenance
//! `<adapter>.current.minted-for` = the packet in the same conditional
//! write. It records `credential.minted` and `.installed`, completes
//! `issue` and `install` (delivery `mount`: the observer pod reads the
//! Secret, so the packet's off-host `delivered` step never readies),
//! verifies by effect that the door resolves the value to
//! `observer:<adapter>` at `current`, records `.verified`, and completes
//! `revoke` with nothing to revoke — no earlier value existed in any of
//! the adapter's slots.
//!
//! "Never held a value" is judged on the RECORD as well as the slots: a
//! registry row whose `rotated_at` records an installation, over empty
//! slots, is a Secret lost or recovered empty — a recovery a person
//! reviews, and nothing is minted ([`judge_never_issued`]). Each phase is
//! posted under a per-packet observation identity, so a phase recorded
//! before its step's completion failed replays on the redelivery instead
//! of landing twice ([`phase_observation`]; review 813aeaf6 F1, F2).
//!
//! WHY A ROTATION IS REFUSED, NOT BUILT. 38d4db5b Q1 decided the old
//! value is "revoked after a day unseen, like the self-issued estate
//! token". The self-issued handler can judge "unseen" because every
//! machine gate keeps a durable tally of the slot each request matched
//! (`credential_rotate_self_issued::judge_drain`). The observer door
//! keeps none: it resolves and passes, and records nothing about which
//! slot a request presented. A rotation built now would either revoke on
//! no evidence (no evidence is not a pass) or keep `previous` valid for
//! ever. So any value, blank-valued provenance or other trace in any of
//! the adapter's slots is refused for a person BEFORE anything is minted,
//! named on the issue step as `issue_refused`, and the held value stays
//! valid. The door's tally, then the rotation, are later cars of
//! 7bfa8db1.
//!
//! A PERSON STARTS IT. The scope step of `rotate-a-credential` is
//! `human_only` and the jobs API requires passkey presence to complete
//! it; this handler re-reads the packet and refuses unless it is a REAL
//! `rotate-a-credential` packet (a simulated or shadow firing still
//! reaches a handler, and the Secret write would be real — backlog
//! 06e6f8c6), open, its scope step is completed, carries
//! `human_only = true`, and names an `emp-*` completer (the checks
//! `broker_transport_key` makes) — so
//! no automation, agent or rule can start a mint by completing the step
//! some other way. The registry row must exist BEFORE anything is
//! minted, as this credential's id, of kind [`REGISTRY_KIND`], for
//! principal `observer:<adapter>`, and live: a row of another kind
//! cannot receive this credential's events.
//!
//! WHAT CALLS IT, as of 2026-12-11. The dispatcher registers it, and one
//! rule per adapter hands it a declaration: the first is `factory-loop`
//! (`broker-mints-the-factory-loop-lifecycle-observer-credential`), with
//! the broker's name-scoped Role on Secret `boss/lifecycle-observer-credential`
//! and the registry row carried in the tree for the operator to publish
//! (`infra/cluster/lifecycle-observer-credential-declaration.toml`). Until
//! that row is published every firing refuses before anything is minted
//! or written to the Secret, and the first mint is a person's scope. The
//! jobs API's mount of the Secret, which the verification needs (car
//! 0a7c80e3), and the observer pod that presents the value
//! (infra/cluster/manifests/boss-factory-observer.yaml, 2026-12-16) were
//! later cars of 7bfa8db1. It touches no other
//! adapter's keys: every key it writes is `<declared adapter>.…`.
//!
//! THE VALUE NEVER ENTERS A PACKET, AN EVENT OR AN ERROR: the adapter,
//! the slot, the Secret path, the value's length and fingerprint, and
//! observed effects only.

use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext, arg_string};
use boss_jobs::credentials::{RotationPhase, credential_fingerprint};
use boss_jobs::observer_credential;
use boss_jobs::runner_credential::slot_of;
use serde_json::{Value as JsonValue, json};
use std::collections::HashMap;
use std::sync::Arc;

use super::common::{StepEvent, dispatcher_reader_header, sim_origin_value};
use super::credential_issuer::{SecretData, SecretStore, WriteAt};
pub use super::credential_rotate_ops_runner::ResolvePoll;
use super::credential_rotate_ops_runner::fresh_value;
use super::credential_subject::{judge_event, judge_packet};
use super::credential_verification::{VerifyMethod, verification_event, verify_fields};

/// The handler's registered name — the `handler = "…"` of its rule, once
/// one is declared.
pub const HANDLER: &str = "credential.rotate.lifecycle-observer";

/// The registry kind of an observer credential's row.
pub const REGISTRY_KIND: &str = "lifecycle-observer-credential";

/// The install step's `delivery`: the observer pod mounts the Secret, so
/// the protocol's off-host `delivered` step never readies.
pub const DELIVERY_MOUNT: &str = "mount";

const SCOPE_KIND: &str = "credential-rotation";
/// The one protocol whose packets this handler mints for.
const PROTOCOL_KIND: &str = "rotate-a-credential";
const SLOTS: [&str; 3] = ["current", "next", "previous"];
const ISSUER: &str = "credential-broker (32 random bytes, base64url)";

/// Which door of the jobs API reads the slots a first mint writes, and the
/// names the record uses for it. The walk is [`FirstMinter`]'s, one
/// definition for the observer's credential and the launcher's
/// (`credential_rotate_launcher`; design b1a57de0 option A: minted "the
/// same way as the observer's"), so a check added here guards both.
pub struct Door {
    /// `observer` or `launcher`, as refusals and evidence name it.
    pub label: &'static str,
    /// The one registry kind a row must have before its credential is
    /// minted: no other door's row can receive it.
    pub registry_kind: &'static str,
    pub header: &'static str,
    pub whoami_path: &'static str,
    pub principal_of: fn(&str) -> String,
}

/// The lifecycle observer's door.
pub static OBSERVER: Door = Door {
    label: "observer",
    registry_kind: REGISTRY_KIND,
    header: observer_credential::HEADER,
    whoami_path: observer_credential::WHOAMI_PATH,
    principal_of: observer_credential::principal_of,
};

/// A slot's Secret key: `<adapter>.<slot>` — the file the door reads.
pub fn slot_key(adapter: &str, slot: &str) -> String {
    format!("{adapter}.{slot}")
}

/// The provenance beside a slot: the rotation packet that put its value
/// there. The door names no slot by it (`slot_of` refuses a third dotted
/// part), so it rides in the same Secret without being a credential.
pub fn minted_for_key(adapter: &str, slot: &str) -> String {
    format!("{adapter}.{slot}.minted-for")
}

// ---------------------------------------------------------------------------
// Pure planning — the decisions under test
// ---------------------------------------------------------------------------

/// One adapter's slots as the Secret holds them, each `(value,
/// minted-for)`. A blank key is no value, as the door reads it. `Debug`
/// names which slots hold something, never a value.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Held {
    slots: [(Option<String>, Option<String>); 3],
}

impl std::fmt::Debug for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut d = f.debug_struct("Held");
        for (name, (value, minted_for)) in SLOTS.iter().zip(&self.slots) {
            d.field(name, &(value.is_some(), minted_for));
        }
        d.finish()
    }
}

impl Held {
    pub fn from_secret(secret: &SecretData, adapter: &str) -> Self {
        let get = |key: String| {
            secret
                .data
                .get(&key)
                .filter(|v| !v.trim().is_empty())
                .cloned()
        };
        Self {
            slots: SLOTS.map(|slot| {
                (
                    get(slot_key(adapter, slot)),
                    get(minted_for_key(adapter, slot)),
                )
            }),
        }
    }
}

/// What the scope firing does with the adapter's slots. `Debug` names the
/// arm and the adopted value's length, never the value, as [`Held`]'s
/// does (review 813aeaf6 F3).
#[derive(Clone, PartialEq, Eq)]
pub enum FirstMint {
    /// No slot has ever held a value: mint.
    Mint,
    /// This packet's value is `current` and nothing else is held: an
    /// earlier firing minted it. Re-use it; mint nothing.
    Minted { value: String },
}

impl std::fmt::Debug for FirstMint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FirstMint::Mint => f.write_str("Mint"),
            FirstMint::Minted { value } => f
                .debug_struct("Minted")
                .field("value_length", &value.len())
                .finish(),
        }
    }
}

/// A first mint needs durable evidence that this credential was never
/// issued, and empty slots are not that evidence: a Secret restored
/// from an earlier backup, or recreated empty by a converge, reads
/// exactly like one that never held a value. The registry row is the
/// durable record — `rotated_at` is stamped by the rotation door's
/// `installed` phase in the same transaction as its event — so a row
/// that records an installation while the slots are empty is a
/// RECOVERY a person reviews, and nothing is minted (review 813aeaf6
/// F2, design 38d4db5b Q1). This packet's own value already in
/// `current` never reaches this judgement: [`FirstMint::Minted`] is
/// adopted without it, which is how a resume after its own install
/// finishes.
pub fn judge_never_issued(
    rotated_at: Option<chrono::DateTime<chrono::Utc>>,
    credential_id: &str,
    adapter: &str,
) -> Result<(), String> {
    match rotated_at {
        None => Ok(()),
        Some(at) => Err(format!(
            "credential {credential_id} records an installation (registry rotated_at {}), but \
             {adapter}'s slots hold no value: the Secret was lost or recovered empty, so this is \
             not a first credential. Minting now would replace an issued credential with no \
             revocation evidence for the old one (design 38d4db5b Q1). This is a recovery a \
             person reviews; nothing is minted",
            at.to_rfc3339()
        )),
    }
}

/// The observation identity of one phase of one rotation packet. The
/// rotation door replays a phase posted again under the same identity
/// and evidence instead of appending a second event — and, for
/// `installed`, instead of advancing `rotated_at` for a value that did
/// not change (review 813aeaf6 F1). A phase and its step's completion
/// are two requests, so a phase that committed before its completion
/// failed is posted again by the redelivery; only this identity makes
/// that post a replay.
pub fn phase_observation(job_id: &str, phase: RotationPhase) -> String {
    format!("{job_id}:{}", phase.as_str())
}

/// Judge the adapter's slots for a first mint by `job_id`. Every refusal
/// is permanent (the Secret says the same on a redelivery), names slots
/// and packets only, and leaves whatever is held valid.
pub fn plan_first_mint(
    held: &Held,
    job_id: &str,
    adapter: &str,
    door: &Door,
) -> Result<FirstMint, String> {
    let [current, next, previous] = &held.slots;
    if let (Some(value), Some(by)) = current
        && by == job_id
        && next == &(None, None)
        && previous == &(None, None)
    {
        return Ok(FirstMint::Minted {
            value: value.clone(),
        });
    }
    let traces: Vec<String> = SLOTS
        .iter()
        .zip(&held.slots)
        .filter(|(_, (value, by))| value.is_some() || by.is_some())
        .map(|(slot, (value, by))| {
            format!(
                "{} {} (minted for {})",
                slot_key(adapter, slot),
                if value.is_some() {
                    "holds a value"
                } else {
                    "is blank but names a packet"
                },
                by.as_deref().unwrap_or("no recorded packet")
            )
        })
        .collect();
    if traces.is_empty() {
        return Ok(FirstMint::Mint);
    }
    Err(format!(
        "this is not {adapter}'s first {label} credential: {}. This handler mints only a first \
         credential: rotating a live one owes the old value's revocation after a day in which \
         nothing presented it (design 38d4db5b Q1), and the {label} credential door keeps no \
         record of which slot a request matched, so there is no evidence to revoke on. Nothing \
         is minted and every held value stays valid. A person decides: end this packet (its \
         abandoned step says how), or wait for the rotation car of backlog 7bfa8db1",
        traces.join("; "),
        label = door.label
    ))
}

/// Re-read the scope on the packet as the record holds it now: the packet
/// is a REAL `rotate-a-credential` packet, open, its scope step completed,
/// marked `human_only`, by a person. The API enforces `human_only` at
/// completion; the completer is checked here as well (the check
/// `broker_transport_key::authorize_preparation` makes), so a step
/// completed any other way mints nothing.
///
/// Partition and kind first (backlog 06e6f8c6, A1 of review b3ed5904;
/// review 5108b4da F1): the dispatcher invokes handlers on simulated and
/// shadow events and marks only their jobs-API writes, while the Secret
/// patch carries no partition — so a packet that is not real would write
/// a real value into the real Secret. A body that never says its
/// partition is refused with it. A packet of another kind carrying a
/// credential-rotation scope step on this Subject is not this protocol's
/// rotation; the rule's `when` filters on `workflow_kind` too, and this
/// re-reads it off the record rather than trusting the firing.
pub fn judge_person_scope(packet: &JsonValue, door: &Door) -> Result<(), String> {
    let partition = packet.get("partition").and_then(JsonValue::as_str);
    if partition != Some("real") {
        return Err(format!(
            "the rotation packet's partition is {}, not real: a simulated or shadow firing \
             still reaches this handler and its Secret write would be real; nothing is minted",
            partition.unwrap_or("unstated")
        ));
    }
    let kind = packet.get("kind").and_then(JsonValue::as_str);
    if kind != Some(PROTOCOL_KIND) {
        return Err(format!(
            "the packet is a `{}`, not a {PROTOCOL_KIND} packet; nothing is minted",
            kind.unwrap_or("")
        ));
    }
    if packet.get("status").and_then(JsonValue::as_str) != Some("open") {
        return Err("the rotation packet is not open; nothing is minted".into());
    }
    let scope = packet
        .get("steps")
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten()
        .find(|s| s.get("spec_slug").and_then(JsonValue::as_str) == Some("scope"))
        .ok_or("the rotation packet has no scope step; nothing is minted")?;
    let person = scope
        .get("completed_by")
        .and_then(JsonValue::as_str)
        .is_some_and(|actor| actor.starts_with("emp-") && actor.len() > 4);
    if scope.get("kind").and_then(JsonValue::as_str) != Some(SCOPE_KIND)
        || scope.get("status").and_then(JsonValue::as_str) != Some("completed")
        || scope.pointer("/metadata/human_only") != Some(&JsonValue::Bool(true))
        || !person
    {
        return Err(format!(
            "{} credentials are minted only on a human_only scope step a person \
             completed, and this packet's scope step is not one; nothing is minted",
            door.label
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The declaration — rule-row data
// ---------------------------------------------------------------------------

struct Declaration<'a> {
    secret_namespace: &'a str,
    secret_name: &'a str,
    credential_id: &'a str,
    adapter: &'a str,
}

impl<'a> Declaration<'a> {
    /// Every refusal here is PERMANENT: the rule row says the same thing
    /// on every redelivery.
    fn parse(args: &'a [(String, Value)], door: &Door) -> Result<Self, HandlerError> {
        let adapter = arg_string(args, "adapter")?;
        // The adapter becomes the prefix of every key written; the door's
        // own grammar judges it, so an adapter the door would never read a
        // slot of cannot be minted for.
        let probe = slot_key(adapter, "current");
        if slot_of(&probe) != Some((adapter, "current")) {
            return Err(HandlerError::Permanent(format!(
                "adapter = {adapter:?} is not an adapter name the {} door reads \
                 (lowercase, digits, inner hyphens), so nothing is minted",
                door.label
            )));
        }
        Ok(Self {
            secret_namespace: arg_string(args, "secret_namespace")?,
            secret_name: arg_string(args, "secret_name")?,
            credential_id: arg_string(args, "credential_id")?,
            adapter,
        })
    }

    fn key(&self, slot: &str) -> String {
        slot_key(self.adapter, slot)
    }

    fn secret(&self) -> String {
        format!("k8s Secret {}/{}", self.secret_namespace, self.secret_name)
    }
}

// ---------------------------------------------------------------------------
// The handler
// ---------------------------------------------------------------------------

/// What the door made of one presented value.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Seen {
    Resolved { adapter: String, slot: String },
    Unresolved,
}

impl Seen {
    fn describe(&self, door: &Door) -> String {
        match self {
            Seen::Resolved { adapter, slot } => {
                format!("resolved to {}, slot {slot}", (door.principal_of)(adapter))
            }
            Seen::Unresolved => "resolved: false".to_string(),
        }
    }
}

struct StepView {
    id: String,
    status: String,
}

/// The first-mint walk behind one [`Door`].
pub(super) struct FirstMinter {
    door: &'static Door,
    client: boss_core::machine_token::Client,
    jobs_base: String,
    secrets: Arc<dyn SecretStore>,
    poll: ResolvePoll,
}

impl FirstMinter {
    pub(super) fn new(
        door: &'static Door,
        jobs_base: impl Into<String>,
        secrets: Arc<dyn SecretStore>,
        poll: ResolvePoll,
    ) -> Self {
        Self {
            door,
            client: super::common::api_client(),
            jobs_base: jobs_base.into(),
            secrets,
            poll,
        }
    }

    fn jobs(&self) -> &str {
        self.jobs_base.trim_end_matches('/')
    }

    /// A read as the dispatcher, stamped in the chain itself (the
    /// dispatcher-actor-stamp lint reads the chain, not a helper's).
    async fn read(&self, url: &str) -> Result<reqwest::Response, HandlerError> {
        self.client
            .get(url)
            .header("x-boss-user", dispatcher_reader_header())
            .header("x-sim-origin", sim_origin_value())
            .send()
            .await
            .map_err(|e| HandlerError::Downstream(format!("GET {url}: {e}")))
    }

    /// The packet as the record holds it now: a rotation of the declared
    /// credential, scoped by a person.
    async fn fetch_steps(
        &self,
        job_id: &str,
        credential_id: &str,
    ) -> Result<HashMap<String, StepView>, HandlerError> {
        let url = format!("{}/api/jobs/{job_id}", self.jobs());
        let resp = self.read(&url).await?;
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
        let packet = super::common::row_or_refuse(body, &format!("GET {url}"))
            .map_err(HandlerError::Downstream)?;
        judge_packet(&packet, credential_id)?;
        judge_person_scope(&packet, self.door).map_err(HandlerError::Permanent)?;
        Ok(packet
            .get("steps")
            .and_then(JsonValue::as_array)
            .into_iter()
            .flatten()
            .filter_map(|s| {
                Some((
                    s.get("spec_slug")?.as_str()?.to_string(),
                    StepView {
                        id: s.get("id")?.as_str()?.to_string(),
                        status: s.get("status")?.as_str()?.to_string(),
                    },
                ))
            })
            .collect())
    }

    /// The registry row must exist BEFORE anything is minted, as this
    /// credential, of the door's kind, for this adapter's principal,
    /// and live: every phase lands through the rotation door, and a value
    /// whose events cannot land — or land on another kind's row — is a
    /// value with no record.
    async fn require_registry_row(
        &self,
        d: &Declaration<'_>,
    ) -> Result<boss_jobs::credentials::CredentialRow, HandlerError> {
        let url = format!("{}/api/credentials/{}", self.jobs(), d.credential_id);
        let resp = self.read(&url).await?;
        match resp.status() {
            s if s.is_success() => {
                let row: boss_jobs::credentials::CredentialRow =
                    resp.json().await.map_err(|_| {
                        HandlerError::Downstream(format!(
                            "GET {url} returned no complete credential registry row; nothing is \
                             minted"
                        ))
                    })?;
                if row.id != d.credential_id
                    || row.kind != self.door.registry_kind
                    || row.principal != (self.door.principal_of)(d.adapter)
                    || row.retired_at.is_some()
                {
                    return Err(HandlerError::Permanent(format!(
                        "credential {} is not a live {} row for principal {}; \
                         nothing is minted",
                        d.credential_id,
                        self.door.registry_kind,
                        (self.door.principal_of)(d.adapter)
                    )));
                }
                Ok(row)
            }
            reqwest::StatusCode::NOT_FOUND => Err(HandlerError::Permanent(format!(
                "credential {} has no registry row (GET {url} answered 404): its rotation \
                 events would have nowhere to land, so nothing is minted",
                d.credential_id
            ))),
            s => Err(HandlerError::Downstream(format!("GET {url} returned {s}"))),
        }
    }

    async fn observed_secret(&self, d: &Declaration<'_>) -> Result<SecretData, HandlerError> {
        let secret = self
            .secrets
            .read_secret(d.secret_namespace, d.secret_name)
            .await
            .map_err(HandlerError::Downstream)?
            .ok_or_else(|| {
                HandlerError::Downstream(format!(
                    "{} does not exist (the converge creates a declared broker Secret empty); \
                     nothing is minted",
                    d.secret()
                ))
            })?;
        if secret.uid.is_empty() || secret.version.is_empty() {
            return Err(HandlerError::Downstream(
                "Secret has no usable UID/version precondition; nothing is minted".into(),
            ));
        }
        Ok(secret)
    }

    /// Mint into `current` with its provenance in one write conditional
    /// on the Secret read, then read it back. A concurrent firing of this
    /// packet that wrote first is adopted; anything else is a retry.
    async fn mint(
        &self,
        d: &Declaration<'_>,
        job_id: &str,
        observed: &SecretData,
    ) -> Result<String, HandlerError> {
        let value = fresh_value();
        let (key, for_key) = (d.key("current"), minted_for_key(d.adapter, "current"));
        let wrote = self
            .secrets
            .write_keys_if(
                d.secret_namespace,
                d.secret_name,
                &[(key.as_str(), value.as_str()), (for_key.as_str(), job_id)],
                observed,
            )
            .await
            .map_err(HandlerError::Downstream)?;
        let readback = self.observed_secret(d).await?;
        let mine = plan_first_mint(
            &Held::from_secret(&readback, d.adapter),
            job_id,
            d.adapter,
            self.door,
        );
        match (wrote, mine) {
            (WriteAt::Written, Ok(FirstMint::Minted { value: held })) if held == value => Ok(value),
            (WriteAt::Moved, Ok(FirstMint::Minted { value: held })) => Ok(held),
            _ => Err(HandlerError::Downstream(format!(
                "{} moved or did not read back this packet's value in {key}; the next firing \
                 reads it again",
                d.secret()
            ))),
        }
    }

    /// Record one phase under [`phase_observation`], so a redelivery's
    /// second post of a phase already on the record is the door's replay,
    /// not a second event. The evidence is a fixed function of the packet
    /// and its own value, so the replay matches; a differing one is the
    /// door's 409, retried and never recorded.
    async fn record_phase(
        &self,
        rule: &str,
        job_id: &str,
        d: &Declaration<'_>,
        phase: RotationPhase,
        mut evidence: JsonValue,
    ) -> Result<(), HandlerError> {
        let url = format!(
            "{}/api/credentials/{}/rotation/{}",
            self.jobs(),
            d.credential_id,
            phase.as_str()
        );
        let Some(fields) = evidence.as_object_mut() else {
            return Err(HandlerError::Permanent(format!(
                "{} evidence is not an object; nothing is recorded",
                phase.event_kind()
            )));
        };
        fields.insert(
            "observation_id".into(),
            json!(phase_observation(job_id, phase)),
        );
        super::common::post_json(&self.client, &url, &evidence, rule).await
    }

    /// Complete one packet step with `fields`. A completed step is left
    /// alone — the redelivery path.
    async fn complete(
        &self,
        rule: &str,
        job_id: &str,
        steps: &HashMap<String, StepView>,
        slug: &str,
        fields: Vec<(&str, String)>,
    ) -> Result<(), HandlerError> {
        let Some(step) = steps.get(slug) else {
            return Err(HandlerError::Permanent(format!(
                "rotation packet {job_id} has no `{slug}` step; this handler walks \
                 rotate-a-credential"
            )));
        };
        if step.status == "completed" {
            return Ok(());
        }
        let fields = fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), json!(v)))
            .collect();
        super::common::complete_step(&self.client, self.jobs(), job_id, &step.id, fields, rule)
            .await
    }

    /// Name on the issue step why nothing was minted, and hand back the
    /// refusal. A failed note still refuses.
    async fn refuse(
        &self,
        rule: &str,
        job_id: &str,
        steps: &HashMap<String, StepView>,
        why: String,
    ) -> HandlerError {
        tracing::warn!(job_id, %why, door = self.door.label, "a first credential mint was refused");
        if let Some(step) = steps.get("issue") {
            let url = format!(
                "{}/api/jobs/{job_id}/steps/{}/metadata",
                self.jobs(),
                step.id
            );
            if let Err(e) = super::common::write_json(
                &self.client,
                reqwest::Method::PATCH,
                &url,
                &json!({ "issue_refused": why }),
                rule,
            )
            .await
            {
                tracing::warn!(job_id, error = %e, "the refusal could not be written on the issue step");
            }
        }
        HandlerError::Permanent(why)
    }

    /// Present `value` to the door and read what it resolved to. The
    /// value rides in the header the door takes off the request before
    /// anything downstream sees it; the answer names an adapter and a
    /// slot, never it.
    async fn whoami(&self, value: &str) -> Result<Seen, HandlerError> {
        let url = format!("{}{}", self.jobs(), self.door.whoami_path);
        let resp = self
            .client
            .get(&url)
            .header("x-boss-user", dispatcher_reader_header())
            .header("x-sim-origin", sim_origin_value())
            .header(self.door.header, value)
            .send()
            .await
            .map_err(|e| HandlerError::Downstream(format!("GET {url}: {e}")))?;
        if !resp.status().is_success() {
            let status = resp.status();
            return Err(HandlerError::Downstream(format!(
                "GET {url} returned {status} — a jobs API without the {} door answers no \
                 resolution",
                self.door.label
            )));
        }
        let body: JsonValue = resp
            .json()
            .await
            .map_err(|e| HandlerError::Downstream(format!("{url}: {e}")))?;
        let text = |k: &str| {
            body.get(k)
                .and_then(JsonValue::as_str)
                .unwrap_or_default()
                .to_string()
        };
        match body.get("resolved").and_then(JsonValue::as_bool) {
            Some(true) => Ok(Seen::Resolved {
                adapter: text("adapter"),
                slot: text("slot"),
            }),
            Some(false) => Ok(Seen::Unresolved),
            None => Err(HandlerError::Downstream(format!(
                "GET {url} answered without `resolved`: not the {} door's whoami",
                self.door.label
            ))),
        }
    }

    /// Ask the door until it resolves `value`, within this invocation's
    /// bound; the last answer either way.
    async fn watch(&self, value: &str) -> Result<Seen, HandlerError> {
        let mut seen = Seen::Unresolved;
        for attempt in 0..self.poll.attempts.max(1) {
            if attempt > 0 && !self.poll.interval.is_zero() {
                tokio::time::sleep(self.poll.interval).await;
            }
            seen = self.whoami(value).await?;
            if seen != Seen::Unresolved {
                break;
            }
        }
        Ok(seen)
    }

    /// The scope firing: the whole first-mint walk, each phase skipped
    /// when its step is already completed.
    async fn first_mint(
        &self,
        rule: &str,
        ev: &StepEvent<'_>,
        d: &Declaration<'_>,
    ) -> Result<(), HandlerError> {
        let job_id = ev.job_id;
        let (label, whoami) = (self.door.label, self.door.whoami_path);
        let steps = self.fetch_steps(job_id, d.credential_id).await?;
        let done = |slug: &str| steps.get(slug).is_some_and(|s| s.status == "completed");
        if ["issue", "install", "verify", "revoke"]
            .iter()
            .all(|s| done(s))
        {
            return Ok(());
        }
        let observed = self.observed_secret(d).await?;
        let value = match plan_first_mint(
            &Held::from_secret(&observed, d.adapter),
            job_id,
            d.adapter,
            self.door,
        ) {
            Err(why) => return Err(self.refuse(rule, job_id, &steps, why).await),
            Ok(FirstMint::Minted { value }) => value,
            Ok(FirstMint::Mint) if done("issue") => {
                return Err(self
                    .refuse(
                        rule,
                        job_id,
                        &steps,
                        format!(
                            "this packet's issue step is completed but {} holds no value it \
                             minted; nothing is minted again",
                            d.key("current")
                        ),
                    )
                    .await);
            }
            Ok(FirstMint::Mint) => {
                let row = self.require_registry_row(d).await?;
                if let Err(why) = judge_never_issued(row.rotated_at, d.credential_id, d.adapter) {
                    return Err(self.refuse(rule, job_id, &steps, why).await);
                }
                self.mint(d, job_id, &observed).await?
            }
        };
        let fingerprint = credential_fingerprint(&value);

        if !done("issue") {
            self.record_phase(
                rule,
                job_id,
                d,
                RotationPhase::Minted,
                json!({"job_id": job_id, "adapter": d.adapter, "issuer": ISSUER,
                       "value_length": value.len()}),
            )
            .await?;
            self.complete(
                rule,
                job_id,
                &steps,
                "issue",
                vec![
                    (
                        "issued",
                        format!(
                            "32 random bytes, base64url ({} characters, fingerprint \
                             {fingerprint}), minted for adapter {} by the credential broker \
                             (credential.minted on the log)",
                            value.len(),
                            d.adapter
                        ),
                    ),
                    (
                        "issuer",
                        format!(
                            "credential-broker ({rule}); no external issuer — the jobs API's {} \
                             credential door is the only verifier",
                            self.door.label
                        ),
                    ),
                ],
            )
            .await?;
        }
        if !done("install") {
            self.record_phase(
                rule,
                job_id,
                d,
                RotationPhase::Installed,
                json!({"job_id": job_id, "adapter": d.adapter,
                       "secret_namespace": d.secret_namespace, "secret_name": d.secret_name,
                       "secret_key": d.key("current"), "value_length": value.len(),
                       "fingerprint": fingerprint, "delivery": DELIVERY_MOUNT}),
            )
            .await?;
            self.complete(
                rule,
                job_id,
                &steps,
                "install",
                vec![
                    (
                        "installed",
                        format!(
                            "{} key {} holds this packet's value ({fingerprint}), {} names this \
                             packet; no earlier value existed in any of {}'s slots",
                            d.secret(),
                            d.key("current"),
                            minted_for_key(d.adapter, "current"),
                            d.adapter
                        ),
                    ),
                    (
                        "permissions",
                        format!("principal {}", (self.door.principal_of)(d.adapter)),
                    ),
                    ("delivery", DELIVERY_MOUNT.to_string()),
                ],
            )
            .await?;
        }
        if !done("verify") {
            let seen = self.watch(&value).await?;
            let want = Seen::Resolved {
                adapter: d.adapter.to_string(),
                slot: "current".to_string(),
            };
            if seen == Seen::Unresolved {
                return Err(HandlerError::Downstream(format!(
                    "not yet: GET {whoami} presenting the value in {} answered {} — \
                     kubelet refreshes a Secret mount in about 60-90 s",
                    d.key("current"),
                    seen.describe(self.door)
                )));
            }
            if seen != want {
                return Err(HandlerError::Permanent(format!(
                    "the value in {} {} — not {} at current: the door reads \
                     something other than this declaration. Nothing more is recorded",
                    d.key("current"),
                    seen.describe(self.door),
                    (self.door.principal_of)(d.adapter)
                )));
            }
            self.record_phase(
                rule,
                job_id,
                d,
                RotationPhase::Verified,
                verification_event(
                    VerifyMethod::Api,
                    json!({"job_id": job_id, "adapter": d.adapter,
                           "observed": seen.describe(self.door)}),
                ),
            )
            .await?;
            let [verified, method] = verify_fields(
                format!(
                    "GET {whoami} presenting the minted value ({fingerprint}) {} — the jobs \
                     API's {label} credential door reads the broker's Secret",
                    seen.describe(self.door)
                ),
                VerifyMethod::Api,
            );
            self.complete(rule, job_id, &steps, "verify", vec![verified, method])
                .await?;
        }
        let revoked = format!(
            "nothing to revoke: this is {}'s first {label} credential, and none of its slots \
             held a value when it was minted",
            d.adapter
        );
        self.record_phase(
            rule,
            job_id,
            d,
            RotationPhase::Revoked,
            json!({"job_id": job_id, "adapter": d.adapter, "revoked": revoked}),
        )
        .await?;
        self.complete(rule, job_id, &steps, "revoke", vec![("revoked", revoked)])
            .await
    }

    /// Judge the declaration and the firing, then walk the first mint. It
    /// answers a scope step and nothing else.
    pub(super) async fn on_scope(
        &self,
        args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let d = Declaration::parse(args, self.door)?;
        let ev = StepEvent::from_payload(&ctx.event_payload)?;
        if uuid::Uuid::parse_str(ev.job_id).is_err() {
            return Err(HandlerError::Permanent(
                "rotation packet identity is not a UUID; nothing read or minted".into(),
            ));
        }
        if ev.kind != SCOPE_KIND {
            return Err(HandlerError::Permanent(format!(
                "{} fired on a `{}` step; this handler mints on `{SCOPE_KIND}` only",
                ctx.rule_name, ev.kind
            )));
        }
        judge_event(&ev, d.credential_id)?;
        self.first_mint(&ctx.rule_name, &ev, &d).await
    }
}

pub struct CredentialRotateLifecycleObserver(FirstMinter);

impl CredentialRotateLifecycleObserver {
    pub fn new(jobs_base: impl Into<String>, secrets: Arc<dyn SecretStore>) -> Arc<Self> {
        Self::with_poll(jobs_base, secrets, ResolvePoll::default())
    }

    pub fn with_poll(
        jobs_base: impl Into<String>,
        secrets: Arc<dyn SecretStore>,
        poll: ResolvePoll,
    ) -> Arc<Self> {
        Arc::new(Self(FirstMinter::new(&OBSERVER, jobs_base, secrets, poll)))
    }
}

#[async_trait]
impl Handler for CredentialRotateLifecycleObserver {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        self.0.on_scope(args, ctx).await
    }
}

#[cfg(test)]
pub(super) mod tests;
