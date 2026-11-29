//! Agents-registry port — the read the door needs, the roster a
//! surface reads, and the one write a tenant's declaration lands by.
//!
//! The read stayed a single question until 2026-09-17 (the registry's
//! rows arrived by migration, and a `list` with no reader would have
//! been scope nobody asked for). Backlog f56155f0 added the reader — a
//! tenant declares its agents in `seeds/agents.toml`, the batch lands
//! them, and `GET /api/agents` is how the declaration is read back and
//! proved — so `list` and `publish` were added beside it.

use async_trait::async_trait;
use boss_core::event::Event;
use boss_core::publish::PublishMode;
use boss_core::publisher::EventStamp;

use super::automations::{
    AUTOMATION_DECLARED, AUTOMATION_PLACED, AUTOMATION_TIER_RECORDED, AUTOMATION_TIER_REVOKED,
    AutomationActor, AutomationsSeedOutcome, RecordedTier, TierRecord, TierRevoke,
};
use super::types::{AgentInput, AgentRow, AgentsBatchOutcome, FieldChange, SeatOutcome};

/// The fact a tenant's declaration leaves: one per agent row the
/// batch INSERTED (backlog d9409039, 2026-09-17). Never per batch:
/// the rebuilders reproduce rows, not requests. A row the registry
/// already held records [`AGENT_UPDATED`] when the declaration moved
/// it, and nothing when it was already as declared.
pub const AGENT_DECLARED: &str = "agent.declared";

/// The fact a declaration leaves when it CHANGES a row the registry
/// already held (backlog 09887242, 2026-09-17): the row as it reads
/// after, the `changes` (field, from, to) the declaration made, and
/// `updated_by`. Until this kind the batch was insert-if-absent, so a
/// tenant that renamed its agent after the first publish read the
/// old name forever — the same defect as the roster's `emp-david`
/// keeping the first publish's location.
pub const AGENT_UPDATED: &str = "agent.updated";

/// Build the `agent.declared` event for one inserted row: the
/// declaration as inserted (id, name, model, caps, and the aliases
/// landed with it), plus `declared_by` — the actor the request signed
/// with, read from the stamp so it is the same value `_actor`
/// carries. One builder for both adapters, so the in-memory double
/// records exactly what the Pg adapter stages on the outbox.
pub fn declared_event(stamp: &EventStamp, row: &AgentInput) -> Result<Event, AgentsError> {
    let mut payload = serde_json::to_value(row).map_err(|e| AgentsError::Storage(e.to_string()))?;
    if let serde_json::Value::Object(map) = &mut payload {
        map.insert(
            "declared_by".to_string(),
            serde_json::Value::String(stamp.actor().to_string()),
        );
    }
    Ok(stamp.event(AGENT_DECLARED, payload))
}

/// Build the `agent.updated` event for one row a declaration changed:
/// the row as it now reads (its aliases included), the changes, and
/// `updated_by` from the stamp — the same one-value rule as
/// `declared_by`.
pub fn updated_event(
    stamp: &EventStamp,
    after: &AgentRow,
    changes: &[FieldChange],
) -> Result<Event, AgentsError> {
    let mut payload =
        serde_json::to_value(after).map_err(|e| AgentsError::Storage(e.to_string()))?;
    if let serde_json::Value::Object(map) = &mut payload {
        map.insert(
            "changes".to_string(),
            serde_json::to_value(changes).map_err(|e| AgentsError::Storage(e.to_string()))?,
        );
        map.insert(
            "updated_by".to_string(),
            serde_json::Value::String(stamp.actor().to_string()),
        );
    }
    Ok(stamp.event(AGENT_UPDATED, payload))
}

#[derive(Debug, thiserror::Error)]
pub enum AgentsError {
    #[error("storage: {0}")]
    Storage(String),
    /// A `default_model` the rate card does not price. The `agents`
    /// table's FK refuses it; named here so the door can answer 422
    /// with the model rather than a storage error.
    #[error("default_model `{0}` is not a rate-card model")]
    Unpriced(String),
}

#[async_trait]
pub trait AgentsRegistry: Send + Sync {
    fn try_lock_selection_rows(
        &self,
    ) -> Result<Option<Box<dyn AgentSelectionRows + '_>>, AgentsError> {
        Err(AgentsError::Storage(
            "agent owner cannot acquire selection without blocking".into(),
        ))
    }
    /// Acquire the actual agent/alias writer boundary before any commit.
    /// The returned guard keeps it held until the selector drops it. No owner
    /// callback can commit twice or report a new failure after effects.
    /// A remote read or a second list is not a commit fence.
    fn lock_selection_rows(&self) -> Result<Box<dyn AgentSelectionRows + '_>, AgentsError> {
        Err(AgentsError::Storage(
            "agent owner cannot fence native selection".into(),
        ))
    }

    /// The registered actor id this login signs as, or `None` when no
    /// alias maps it. `None` is an answer — the door treats it as an
    /// unresolved login, which during the migration window is admitted
    /// and counted — and `Err` is the registry failing to answer at
    /// all, which is a different fact and is logged as one.
    async fn resolve_login(&self, login: &str) -> Result<Option<String>, AgentsError>;

    /// Every registered agent with its aliases, ordered by id.
    async fn list(&self) -> Result<Vec<AgentRow>, AgentsError>;

    /// Land a tenant's declarations, one transaction: a row the
    /// registry does not hold is inserted; a row it holds is, under
    /// [`PublishMode::InsertIfAbsent`] (the default), KEPT with the
    /// declared fields it differs on named in the outcome — THE
    /// INSTANCE IS THE TRUTH (design e187198f, 2026-09-18: until then
    /// the declaration overwrote the row on every publish, and the
    /// publish runs at every boot, so an operator's edit lived until
    /// the next converge) — and under [`PublishMode::Take`] UPDATED on
    /// every declared field that differs, the outcome naming each
    /// change (a declaration is the whole row, since [`AgentInput`] is
    /// the table's columns). A declared alias nobody holds lands under
    /// the declared id in either mode (an alias is its own row); one
    /// another agent holds is kept there under the default and moved
    /// under take. An alias the tenant does not declare is never
    /// touched. Rows arrive already validated (`validate_agent`); an
    /// unpriced `default_model` is the one refusal the registry
    /// itself makes.
    ///
    /// Every row inserted records one [`AGENT_DECLARED`] event and
    /// every row changed one [`AGENT_UPDATED`] event, both built from
    /// `stamp` in that same transaction; a row kept or already as
    /// declared records nothing (backlog d9409039 — until then a
    /// tenant's agents left no audit-log fact).
    async fn publish(
        &self,
        rows: &[AgentInput],
        mode: PublishMode,
        stamp: &EventStamp,
    ) -> Result<AgentsBatchOutcome, AgentsError>;

    /// Seat agent `id` at `stations`, in order, writing that column and
    /// NO other, and only while the row's held seats equal `expected` —
    /// the seats the caller read (backlog cdbebc22; review 1a49c3a7
    /// finding 1: the page's first cut took the whole row back through
    /// [`Self::publish`], so a role another writer narrowed between its
    /// read and its write was restored). The compare and the write are
    /// one transaction holding the row, so two seat edits cannot lose
    /// each other either. A change records one [`AGENT_UPDATED`] naming
    /// the seats alone; seats already as asked write and record
    /// nothing. Seats arrive validated (`validate_seats`, the station
    /// registry); the registry checks only what it holds.
    ///
    /// A registry with no seat door (the tests' hand-rolled doubles)
    /// answers `Err`: it never answers a seat it did not write.
    async fn seat(
        &self,
        id: &str,
        expected: &[String],
        stations: &[String],
        stamp: &EventStamp,
    ) -> Result<SeatOutcome, AgentsError> {
        let _ = (expected, stations, stamp);
        Err(AgentsError::Storage(format!(
            "this agents registry has no seat door; {id} was not seated"
        )))
    }

    /// Every writing automation's row, ordered by id (byte order) — the
    /// automation half of the registry (backlog ddf0773e, design
    /// abf9eeae car 1; `super::automations` says why it is a table of
    /// its own). Nothing decides on it yet: it is read by `GET
    /// /api/agents/automations` and by the report that names a writer
    /// with no row.
    async fn list_automations(&self) -> Result<Vec<AutomationActor>, AgentsError>;

    /// Land the platform bundle, one transaction, INSERT-IF-ABSENT and
    /// nothing else: a row the registry lacks is inserted and records
    /// one [`AUTOMATION_DECLARED`] built from `stamp`; a row it holds is
    /// KEPT as it is (design e187198f — an operator who narrows a role
    /// keeps the narrowing across every boot), with the declared fields
    /// it differs on named in the outcome. Rows arrive validated
    /// (`automations::validate_all`). There is no update path here by
    /// design: changing a held row's role is a decision with its own
    /// door, which this car does not open.
    async fn declare_automations(
        &self,
        rows: &[AutomationActor],
        stamp: &EventStamp,
    ) -> Result<AutomationsSeedOutcome, AgentsError>;

    /// REVOKE the tier automation row `id` records, writing
    /// `access_tier` and NO other column, in one transaction holding the
    /// row: the tier is read under the lock, the write is conditional on
    /// it, and one [`AUTOMATION_TIER_REVOKED`] built from `stamp` and
    /// `why` is staged on the outbox beside it (backlog fdc9901d, design
    /// 308ccde1). A row with no tier is [`TierRevoke::NoTier`] and an
    /// absent one [`TierRevoke::NotHeld`]; neither writes or records.
    ///
    /// A RECORD is [`Self::record_automation_tier`]'s, and needs the
    /// owner's passkey; this narrows and needs none (design 308ccde1 Q1).
    /// The pin `only_the_seed_and_the_tier_door_write_an_automation_tier`
    /// holds the tree to those two writers and the seed's insert.
    ///
    /// A registry with no tier door (the tests' hand-rolled doubles)
    /// answers `Err`: it never answers a revoke it did not write.
    async fn revoke_automation_tier(
        &self,
        id: &str,
        why: &str,
        stamp: &EventStamp,
    ) -> Result<TierRevoke, AgentsError> {
        let _ = (why, stamp);
        Err(AgentsError::Storage(format!(
            "this agents registry has no tier door; {id}'s tier was not revoked"
        )))
    }

    /// RECORD tier `new` on automation row `id`, approved by packet
    /// `approval` (design 308ccde1 Q1, backlog fdc9901d). In ONE
    /// transaction holding the row: the tier is read under the lock, the
    /// approval packet's `approve` step is read under a lock of its own
    /// and judged against the row, the old tier and `new`
    /// ([`super::tier_approval::judge`], with `approvers` the employees
    /// who may sign), the approval is SPENT by inserting its id into
    /// `automation_tier_approvals` (its key makes a second spend a
    /// conflict), `access_tier` alone is written conditional on the tier
    /// read, and one [`AUTOMATION_TIER_RECORDED`] is staged on the outbox.
    /// Every other answer writes and states nothing.
    ///
    /// A registry with no tier door — the in-memory adapter included,
    /// which holds no packets to judge — answers `Err`: it never answers
    /// a record it did not write.
    async fn record_automation_tier(
        &self,
        id: &str,
        new: RecordedTier,
        approval: uuid::Uuid,
        approvers: &[String],
        why: &str,
        stamp: &EventStamp,
    ) -> Result<TierRecord, AgentsError> {
        let _ = (new, approval, approvers, why, stamp);
        Err(AgentsError::Storage(format!(
            "this agents registry has no tier record door; {id}'s tier was not recorded"
        )))
    }

    /// Stage the login door's count — one
    /// [`super::door::UNRESOLVED_LOGIN`] event, built by the door — on
    /// the transactional outbox, in a transaction of its own. The count
    /// IS the fact: the door changes no row, so there is no domain write
    /// for it to join, and the request's own write commits in the
    /// handler's transaction after it. Until 2026-11-10 the door
    /// published it straight to the bus, so on a dark bus the count was
    /// logged and DROPPED (backlog 2e45840a, design ad9519bc part d);
    /// staged here, the relay delivers it when the bus returns.
    ///
    /// A registry that stages no facts (the tests' hand-rolled doubles)
    /// answers `Err`, and the door logs that at ERROR: it never answers
    /// `Ok` for a count it did not keep.
    async fn count_unresolved_login(&self, event: &Event) -> Result<(), AgentsError> {
        Err(AgentsError::Storage(format!(
            "this agents registry stages no facts; {} {} was not counted",
            event.kind, event.id
        )))
    }
}

/// Complete rows observed while the actual owner writer guard remains held.
/// Acquisition errors precede effects; dropping the guard is infallible.
pub trait AgentSelectionRows {
    fn rows(&self) -> &[AgentRow];
    fn automations(&self) -> &[AutomationActor];
}

/// Build the `automation.declared` event for one inserted row: the row
/// as declared plus `declared_by`, the stamp's actor — the
/// [`declared_event`] shape, one builder for both adapters.
pub fn automation_declared_event(
    stamp: &EventStamp,
    row: &AutomationActor,
) -> Result<Event, AgentsError> {
    let mut payload = serde_json::to_value(row).map_err(|e| AgentsError::Storage(e.to_string()))?;
    if let serde_json::Value::Object(map) = &mut payload {
        map.insert(
            "declared_by".to_string(),
            serde_json::Value::String(stamp.actor().to_string()),
        );
    }
    Ok(stamp.event(AUTOMATION_DECLARED, payload))
}

/// Build the `automation.placed` event for one held row the seed moved
/// to its bundle row's station: where it stands now, where it stood
/// `from`, and `placed_by`, the stamp's actor — one builder for both
/// adapters (backlog 096a4354).
pub fn automation_placed_event(
    stamp: &EventStamp,
    id: &str,
    from: Option<&str>,
    station: &str,
) -> Event {
    stamp.event(
        AUTOMATION_PLACED,
        serde_json::json!({
            "id": id,
            "station": station,
            "from": from,
            "placed_by": stamp.actor().to_string(),
        }),
    )
}

/// Build the `automation.tier.recorded` event for one row the tier door
/// recorded on: the id, `old` (null — a record lands only on a row with
/// no tier), `new`, the `actor` (the stamp's), the `why`, the `approval`
/// packet the owner's passkey signed and who it names as `approved_by`
/// (backlog fdc9901d, design 308ccde1 Q1).
pub fn automation_tier_recorded_event(
    stamp: &EventStamp,
    id: &str,
    new: RecordedTier,
    approval: uuid::Uuid,
    approved_by: &str,
    why: &str,
) -> Event {
    stamp.event(
        AUTOMATION_TIER_RECORDED,
        serde_json::json!({
            "id": id,
            "old": serde_json::Value::Null,
            "new": new.as_str(),
            "actor": stamp.actor().to_string(),
            "why": why,
            "approval": approval.to_string(),
            "approved_by": approved_by,
        }),
    )
}

/// Build the `automation.tier.revoked` event for one row the tier door
/// revoked: the id, the `old` tier, `new` (null), the `actor` — the
/// stamp's, so it is the same value `_actor` carries — and the `why` the
/// caller gave (backlog fdc9901d, design 308ccde1). One builder for both
/// adapters.
pub fn automation_tier_revoked_event(
    stamp: &EventStamp,
    id: &str,
    old: RecordedTier,
    why: &str,
) -> Event {
    stamp.event(
        AUTOMATION_TIER_REVOKED,
        serde_json::json!({
            "id": id,
            "old": old.as_str(),
            "new": serde_json::Value::Null,
            "actor": stamp.actor().to_string(),
            "why": why,
        }),
    )
}
