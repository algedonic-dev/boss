//! Credentials-registry port — the two reads every consumer needs,
//! plus the ONE write the rotation path owes the log.
//!
//! Reads stay deliberately minimal (`list` / `get`), the same
//! reasoning as `DeliveryPolicyRepository`: the registry's row
//! authors are migrations (new credentials, corrected facts), and an
//! endpoint that could mutate arbitrary row facts would be scope
//! nobody asked for.
//!
//! The write exists because the rotation path is a dispatcher
//! handler, and dispatcher handlers own no database — they speak
//! HTTP to the public surface like any caller (the census-door
//! precedent). `record_rotation` is that one write: record the
//! phase's `credential.*` event and, on the install phase, stamp
//! `rotated_at` — the two facts landing in ONE transaction so the
//! row and the log cannot disagree about whether a rotation was
//! recorded.
//!
//! The one other write is `retire` (backlog eb88a82a, 2026-11-21):
//! `retired_at` and its `credential.retired` fact, in one transaction,
//! because a retirement written as prose in `notes` by a migration
//! (20260930234959) left the log nothing to rebuild and the tenant
//! export nothing to filter on. Nothing else on the row is writable
//! through this port.

use async_trait::async_trait;

use boss_core::event::Event;
use boss_core::publisher::EventStamp;

use super::types::{
    CREDENTIAL_DECLARED, CREDENTIAL_RETIRED, CredentialInput, CredentialRow,
    CredentialsBatchOutcome, Retirement, RotationPhase,
};

/// Build the `credential.retired` event for one row the retire door
/// moved to retired: `credential_id`, the caller's `reason`, and
/// `retired_by` — the stamp's actor, the value `_actor` carries. The
/// row's `retired_at` is `stamp.timestamp`, the instant this event
/// carries, so the replay in `rebuild.rs` sets what the door set. One
/// builder for both adapters, as [`declared_event`] is. No value: a
/// retirement says THAT nothing reads the credential, never what it was.
pub fn retired_event(stamp: &EventStamp, id: &str, reason: &str) -> Event {
    stamp.event(
        CREDENTIAL_RETIRED,
        serde_json::json!({
            "credential_id": id,
            "reason": reason,
            "retired_by": stamp.actor().to_string(),
        }),
    )
}

/// The id a `credential.retired` fact retires, read off its payload —
/// the one parse both adapters' replays share.
pub fn retired_id(event: &Event) -> Result<&str, CredentialsError> {
    if event.kind != CREDENTIAL_RETIRED {
        return Err(CredentialsError::ObservationConflict);
    }
    event
        .payload
        .get("credential_id")
        .and_then(serde_json::Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or(CredentialsError::ObservationConflict)
}

/// Build the `credential.declared` event for one inserted row: the
/// declaration as inserted plus `declared_by` — the actor the request
/// signed with, read from the stamp so it is the same value `_actor`
/// carries — and `tenant_id`, the declaring instance. One builder for
/// both adapters, so the in-memory double records exactly what the Pg
/// adapter stages on the outbox. Locations and consumers only, never a
/// value: the input shape has no field one could ride in.
pub fn declared_event(
    stamp: &EventStamp,
    tenant_id: &str,
    row: &CredentialInput,
) -> Result<Event, CredentialsError> {
    let mut payload =
        serde_json::to_value(row).map_err(|e| CredentialsError::Storage(e.to_string()))?;
    if let serde_json::Value::Object(map) = &mut payload {
        map.insert(
            "declared_by".to_string(),
            serde_json::Value::String(stamp.actor().to_string()),
        );
        map.insert(
            "tenant_id".to_string(),
            serde_json::Value::String(tenant_id.to_string()),
        );
    }
    Ok(stamp.event(CREDENTIAL_DECLARED, payload))
}

#[derive(Debug, thiserror::Error)]
pub enum CredentialsError {
    #[error("invalid phase observation: {0}")]
    InvalidObservation(String),
    #[error("phase observation conflicts with its original receipt")]
    ObservationConflict,
    #[error("storage: {0}")]
    Storage(String),
    /// A rotation write named a credential the registry does not
    /// know. A loud, distinct variant rather than a silent no-op:
    /// an absent row is a finding (the read door's 404 posture),
    /// and recording a rotation event against nothing would detach
    /// the event from the registry row it exists to annotate.
    #[error("no credential {0:?} in the registry")]
    UnknownCredential(String),
}

#[async_trait]
pub trait CredentialsRegistry: Send + Sync {
    /// Authenticate an installation observation against the original installed
    /// receipt and retain acknowledgment in the same owner transaction/outbox.
    async fn record_delivery(
        &self,
        _context: &super::runner_delivery::ResolvedDelivery,
        _stamp: &EventStamp,
    ) -> Result<super::receipt::RotationOutcome, CredentialsError> {
        Err(CredentialsError::Storage(
            "authenticated delivery owner unavailable".into(),
        ))
    }
    /// Read an original acknowledgment; no mutable packet marker is proof.
    async fn delivery_receipt(
        &self,
        _id: &str,
        _attempt: uuid::Uuid,
    ) -> Result<Option<super::receipt::RotationReceipt>, CredentialsError> {
        Err(CredentialsError::Storage(
            "authenticated delivery owner unavailable".into(),
        ))
    }
    /// Restore an original phase fact without publishing a second fact.
    async fn restore_rotation(&self, _event: &Event) -> Result<(), CredentialsError> {
        Err(CredentialsError::Storage(
            "phase restoration is unavailable".into(),
        ))
    }
    /// Replay one `credential.retired` fact onto a row: set `retired_at`
    /// to the fact's own timestamp unless the row is already retired,
    /// emitting nothing. The in-memory double's half of the rebuild —
    /// Postgres replays from `audit_log` in `rebuild::rebuild_credentials`
    /// and, like `restore_rotation`, takes no caller-supplied event.
    async fn restore_retirement(&self, _event: &Event) -> Result<(), CredentialsError> {
        Err(CredentialsError::Storage(
            "retirement restoration is unavailable".into(),
        ))
    }

    /// Retire one credential (backlog eb88a82a): stamp `retired_at`
    /// with `stamp.timestamp` and record ONE `credential.retired` fact
    /// ([`retired_event`]) in the same transaction. Nothing else on the
    /// row changes — the row stays, as a revoked credential's always
    /// has. A row already retired is answered as it stands with
    /// `recorded: false` and no second fact (idempotence); an unknown
    /// id is [`CredentialsError::UnknownCredential`]. `reason` is the
    /// caller's, validated at the door.
    async fn retire(
        &self,
        id: &str,
        reason: &str,
        stamp: &EventStamp,
    ) -> Result<Retirement, CredentialsError>;

    /// Every credential the registry knows, ordered by id so the
    /// rendered list is stable run to run.
    async fn list(&self) -> Result<Vec<CredentialRow>, CredentialsError>;

    /// One credential by its durable id, or `None` when the registry
    /// holds no such row. `None` is an answer, not an error — the
    /// HTTP door turns it into a 404 that names the id.
    async fn get(&self, id: &str) -> Result<Option<CredentialRow>, CredentialsError>;

    /// Admit an instance's declarations, insert-if-absent by id (the
    /// classes batch idiom; backlog ee368d0c): a row already there is
    /// KEPT as it is — its `rotated_at` and the notes the rotation
    /// path wrote are book-keeping the declaration must not erase —
    /// and a second publish inserts nothing new. One
    /// `credential.declared` fact per row inserted, staged in the
    /// insert's own transaction, none for a kept row. Validation is
    /// the caller's (`validate_credential`), the same check at every
    /// door.
    async fn publish(
        &self,
        tenant_id: &str,
        declared: &[CredentialInput],
        stamp: &EventStamp,
    ) -> Result<CredentialsBatchOutcome, CredentialsError>;

    /// Record one rotation phase: append the phase's `credential.*`
    /// event (kind from [`RotationPhase::event_kind`], envelope from
    /// `stamp`) and — for [`RotationPhase::Installed`], the moment
    /// the value last changed — stamp the row's `rotated_at` with
    /// the SAME instant the event carries (`stamp.timestamp`), so
    /// live row and replayed row agree.
    ///
    /// `evidence` is the caller-owned payload: identifiers and
    /// observed effects only, NEVER a value — the door's module doc
    /// owns that rule; this port trusts its instrument the way the
    /// census door trusts its handler.
    async fn record_rotation(
        &self,
        id: &str,
        phase: RotationPhase,
        evidence: serde_json::Value,
        stamp: &EventStamp,
    ) -> Result<super::receipt::RotationOutcome, CredentialsError>;
}
