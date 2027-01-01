//! A station pull is an owned READY claim and its conserved selection receipt.
//!
//! HTTP reads may prepare authorization, but only the repository transaction
//! decides whether that prepared packet is still the eligible head.

use std::borrow::Borrow;
use std::collections::{BTreeMap, BTreeSet};

use boss_core::job::{Job, JobStatus, Step, StepStatus};
use serde_json::Value;

use crate::lent_rank::LentRanks;
use crate::{
    audience::{self, Authority, Holder},
    port::{JobScope, JobsError},
    registry::WorkflowSpec,
    selection_phases::{Phase, PullLine, SelectionPhases},
    selection_population::Packet,
    stations::StationSpec,
};

pub const SELECTION_PRE_COMMIT_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);

pub(crate) fn native_calendar_request(
    observation: &crate::station_claim::NativeAuthorityObservation,
    stored: &boss_core::job::Step,
    at: chrono::DateTime<chrono::Utc>,
) -> Result<
    Option<(
        boss_core::calendar::ReservationRequest,
        boss_policy_client::Decision,
    )>,
    JobsError,
> {
    let request = crate::calendar_hook::start_request(stored, observation.ingress.actor_id())
        .map_err(|error| JobsError::SelectionConflict(error.to_string()))?;
    let Some(request) = request else {
        return Ok(None);
    };
    let control = boss_policy_client::controls::CREATE_SCHEDULE;
    let id = boss_policy_client::types::rule_id(
        &observation.user.role,
        &control.resource(),
        control.action(),
    );
    let (decision, _) = boss_policy_client::engine::evaluate_snapshot(
        &observation.user,
        control.action(),
        &control.resource(),
        &observation.overrides,
        observation.rules.iter().find(|row| row.id == id),
        at,
    );
    let boss_policy_client::Decision::Allow { ref scope } = decision else {
        return Err(JobsError::SelectionConflict(
            "native policy refuses current schedule-create authority".into(),
        ));
    };
    if !boss_policy_client::writes::scope_reaches(
        scope,
        &observation.user,
        Some(&request.subject.id),
    ) {
        return Err(JobsError::SelectionConflict(
            "native schedule-create scope does not reach the stored assignee".into(),
        ));
    }
    Ok(Some((request, decision)))
}

pub(crate) fn require_native_claim_constraints(
    observation: &crate::station_claim::NativeAuthorityObservation,
    context: &crate::station_claim::SelectionContext,
) -> Result<(), JobsError> {
    require_native_executor(observation, &context.validated_step, &context.validated_job)?;
    if let Some(tree) = &context.tree_selection
        && tree.executor != observation.pull_executor()
    {
        return Err(JobsError::SelectionConflict(
            "tree executor inputs disagree with the consumed native actor".into(),
        ));
    }
    let agent = observation.agents.iter().find(|agent| {
        agent.id == observation.user.id
            || agent
                .aliases
                .iter()
                .any(|alias| alias == &observation.user.id)
    });
    if let Some(capability) = &context.station.capability {
        let roles: Vec<&str> = std::iter::once(observation.user.role.as_str())
            .chain(agent.and_then(|agent| agent.role.as_deref()))
            .collect();
        if !capability.admits_roles(&roles) {
            return Err(JobsError::SelectionConflict(
                "native actor role is not admitted by station capability".into(),
            ));
        }
        let models: Vec<String> = agent
            .iter()
            .map(|agent| agent.default_model.clone())
            .collect();
        if !capability.models.is_empty() && !capability.allows_model(&models) {
            return Err(JobsError::SelectionConflict(
                "native actor model is not admitted by station capability".into(),
            ));
        }
    }
    if crate::human_only::declared(&context.validated_step.metadata)
        && crate::owner_resolution::is_automation_shaped(&observation.user.id)
    {
        return Err(JobsError::SelectionConflict(
            "native machine actor cannot hold a human-only step".into(),
        ));
    }
    Ok(())
}

pub(crate) fn require_native_executor(
    observation: &NativeAuthorityObservation,
    step: &Step,
    job: &Job,
) -> Result<Value, JobsError> {
    let caller = crate::field_writer::CredentialedCaller {
        actor_id: observation.ingress.actor_id.clone(),
        principal: observation.ingress.principal.clone(),
        host: observation.ingress.host.clone(),
    };
    let host = job
        .metadata
        .get(crate::field_writer::HOST_KEY)
        .and_then(Value::as_str);
    let required = crate::credential_executor::judge(&step.metadata, Some(&caller), host)
        .map_err(JobsError::SelectionConflict)?
        .is_some();
    Ok(
        serde_json::json!({"required":required,"declaration":step.metadata.get(crate::credential_executor::KEY),
        "packet_host":host,"resolved_principal":caller.principal,"resolved_host":caller.host,
        "method":"existing credential executor judge consumes sealed authenticated ingress"}),
    )
}

pub(crate) fn require_native_step_authority(
    observation: &crate::station_claim::NativeAuthorityObservation,
    before: &boss_core::job::Step,
    at: chrono::DateTime<chrono::Utc>,
) -> Result<serde_json::Value, JobsError> {
    let agent = observation.agents.iter().find(|agent| {
        agent.id == observation.user.id
            || agent
                .aliases
                .iter()
                .any(|alias| alias == &observation.user.id)
    });
    let (holder, authority) = audience::reading(
        &before.metadata,
        before.assignee_id.as_deref(),
        |id| {
            id == observation.user.id
                || agent.is_some_and(|agent| {
                    agent.id == id || agent.aliases.iter().any(|alias| alias == id)
                })
        },
        |role| observation.user.role == role || agent.and_then(|a| a.role.as_deref()) == Some(role),
    );
    let (authority, role_matches) = match authority {
        Authority::Unnamed => {
            return Ok(
                serde_json::json!({"required": false, "reason": "step declares no authority role"}),
            );
        }
        Authority::Held(role) => (role, true),
        Authority::NotHeld(role) => (role, false),
    };
    let handed = holder == Holder::Caller;
    if handed || role_matches {
        return Ok(
            serde_json::json!({"required": true, "authority_role": authority,
            "actor": observation.user.id, "handed_to_actor": handed, "role_matches": role_matches,
            "evaluated_at": at, "permission_checks": []}),
        );
    }
    let assign = boss_policy_client::controls::UPDATE_STEP_ASSIGN;
    let mut checks = Vec::new();
    for (action, resource) in [
        (
            boss_policy_client::Action::SignOff,
            boss_policy_client::Resource::new(format!("step-signoff:{authority}")),
        ),
        (assign.action(), assign.resource()),
    ] {
        let id = boss_policy_client::types::rule_id(&observation.user.role, &resource, action);
        let (decision, expiry) = boss_policy_client::engine::evaluate_snapshot(
            &observation.user,
            action,
            &resource,
            &observation.overrides,
            observation.rules.iter().find(|rule| rule.id == id),
            at,
        );
        let allowed = matches!(decision, boss_policy_client::Decision::Allow { .. });
        checks.push(serde_json::json!({"action": action, "resource": resource,
            "user": observation.user, "decision": decision, "expiry": expiry}));
        if allowed {
            return Ok(
                serde_json::json!({"required": true, "authority_role": authority,
                "actor": observation.user.id, "handed_to_actor": false, "role_matches": false,
                "evaluated_at": at, "permission_checks": checks}),
            );
        }
    }
    Err(JobsError::SelectionConflict(
        "native policy refuses current step authority".into(),
    ))
}

pub enum SelectionResult {
    Claimed {
        step: Box<Step>,
        receipt: SelectionReceipt,
    },
    Refused {
        receipt: SelectionReceipt,
    },
    Replayed(SelectionReceipt),
}

/// Which Empty receipt write actually happened, for the pull's closing line.
pub enum EmptyPullWrite {
    Recorded(SelectionReceipt),
    Replayed(SelectionReceipt),
}

/// Only a server credential resolver constructs this identity. A mode
/// observation by itself authenticates nobody, and no header deserializes it.
#[derive(Clone, Debug)]
pub struct AuthenticatedSelectionIngress {
    actor_id: String,
    principal: String,
    host: Option<String>,
    mode: boss_core::machine_gate::RequestModeObservation,
    /// The pre-commit budget this request runs under, carried with its
    /// ingress so every reader of the deadline takes the same one. A
    /// credential-resolved request always carries
    /// `SELECTION_PRE_COMMIT_BUDGET`; only a test can state another
    /// (`with_budget`), because 37 native-selection tests that judged an
    /// answer were measuring the gate's database contention against the
    /// production five seconds instead (f10419f9, gate bb1fbbde), and the
    /// integration tests did the same on gate 7563df44 (backlog d7e5b016).
    budget: std::time::Duration,
    /// Time the request had already spent when the machine gate observed
    /// it: zero for every credential-resolved request. A fixture states the
    /// io.full stall a gate drive measured, so every reader of the deadline
    /// judges a request that has already lost it, rather than the test
    /// waiting for a stall or a stalled drive deciding it (backlog d7e5b016).
    spent: std::time::Duration,
    /// Where that budget went, for the refusal and the log (312c9917).
    /// Every clone of this ingress writes the one account.
    phases: SelectionPhases,
}
impl AuthenticatedSelectionIngress {
    pub(crate) fn from_credential(
        caller: &crate::field_writer::CredentialedCaller,
        mode: boss_core::machine_gate::RequestModeObservation,
    ) -> Self {
        Self {
            actor_id: caller.actor_id.clone(),
            principal: caller.principal.clone(),
            host: caller.host.clone(),
            mode,
            budget: SELECTION_PRE_COMMIT_BUDGET,
            spent: std::time::Duration::ZERO,
            phases: SelectionPhases::default(),
        }
    }
    /// Robot claims use the estate door and their own named identity (1f04d9c6,
    /// conductor decision 2026-11-14). Only the machine gate can provide this
    /// witness: admission in off/report mode alone authenticates nobody.
    /// The header supplies no grants; the native owner reads the actor's row
    /// and policy. This transport proof never becomes a runner writer grant.
    pub(crate) fn from_machine(
        user: &boss_policy_client::User,
        _estate: &boss_core::machine_gate::VerifiedEstate,
        mode: boss_core::machine_gate::RequestModeObservation,
    ) -> Option<Self> {
        if user.id.trim().is_empty() || user.id == boss_policy_client::User::ANONYMOUS_ID {
            return None;
        }
        Some(Self {
            actor_id: user.id.clone(),
            principal: "machine:estate".into(),
            host: None,
            mode,
            budget: SELECTION_PRE_COMMIT_BUDGET,
            spent: std::time::Duration::ZERO,
            phases: SelectionPhases::default(),
        })
    }
    /// A fixture's ingress clock: the admitted request reports `spent`
    /// already gone before the gate observed it, so `started` and
    /// `deadline` (and every deadline read off them) move back together
    /// (backlog d7e5b016). Test-support only; production keeps zero.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_time_already_spent(mut self, spent: std::time::Duration) -> Self {
        self.spent = spent;
        self
    }
    /// A test's own budget for the same admitted request: its origin stays
    /// the original ingress, only the length is the test's (f10419f9).
    /// Test-support only, so the integration tests reach it (d7e5b016).
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_budget(mut self, budget: std::time::Duration) -> Self {
        self.budget = budget;
        self
    }
    pub fn actor_id(&self) -> &str {
        &self.actor_id
    }
    pub fn started(&self) -> std::time::Instant {
        let observed = self.mode.started();
        observed.checked_sub(self.spent).unwrap_or(observed)
    }
    /// The one absolute pre-commit deadline: ingress plus its budget, on
    /// tokio's clock. Every reader of the deadline compares it with
    /// `tokio::time::Instant::now()`, so all of them read ONE clock. Review
    /// a0fd6902 measured why that matters: as a `std::time::Instant`, a
    /// post-COMMIT check against the std clock survived the commit test,
    /// which can expire only the clock it moves (f10419f9). In production
    /// the two clocks are the same clock.
    pub fn deadline(&self) -> tokio::time::Instant {
        tokio::time::Instant::from_std(self.started()) + self.budget
    }
    /// The pull is now in `phase`; the one before it has finished.
    pub(crate) fn enter(&self, phase: Phase) {
        self.phases.enter(self.started(), phase);
    }
    /// `error`, also naming where the budget went when the budget is what
    /// ran out. Called once, by the door that answers the refusal.
    pub(crate) fn name_phases(&self, error: JobsError) -> JobsError {
        self.phases.named(self.started(), error)
    }
    /// The one server log line this pull will leave, however it ends.
    pub(crate) fn closing_line(&self, request_id: uuid::Uuid) -> PullLine {
        PullLine::open(request_id, self.started(), self.phases.clone())
    }
    /// Cancel only read-only HTTP preparation, never mutation or COMMIT.
    pub(crate) async fn prepare<T>(
        &self,
        read: impl std::future::Future<Output = T>,
    ) -> Result<T, JobsError> {
        let deadline = self.deadline();
        let expired = || {
            self.name_phases(JobsError::SelectionConflict(
                "selection ingress deadline expired during preparation".into(),
            ))
        };
        if tokio::time::Instant::now() >= deadline {
            return Err(expired());
        }
        tokio::time::timeout_at(deadline, read)
            .await
            .map_err(|_| expired())
    }
    pub fn observation(&self) -> Value {
        serde_json::json!({"actor_id": self.actor_id, "principal": self.principal, "host": self.host,
            "machine_mode": self.mode.mode().name(), "pre_dispatch_budget_ms": self.budget.as_millis(),
            "source": "server-resolved credential and machine gate ingress observation"})
    }
}

fn has_population_evidence_beyond_head(read: &Value) -> bool {
    read.get("urgent_builder_feed").is_some()
        || read.get("withheld_for_urgent").is_some()
        || read.get("unavailable_pins").is_some()
        || read["skipped_unavailable_pin"]
            .as_u64()
            .is_some_and(|count| count > 0)
}

/// The exact server artifact and a parsed view derived only from that text.
/// Serving the text avoids reserializing a historical receipt on replay.
#[derive(Debug, Clone, PartialEq)]
pub struct SelectionReceipt {
    json: String,
    value: Value,
}

impl SelectionReceipt {
    pub fn from_value(value: Value) -> Result<Self, JobsError> {
        Self::from_value_before(value, None)
    }
    fn from_value_before(
        value: Value,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Self, JobsError> {
        validate_owner_copy_before(&value, deadline)?;
        let json = crate::selection_serialization::json(&value, deadline)?;
        Ok(Self { json, value })
    }
    pub fn from_json(json: String) -> Result<Self, JobsError> {
        let value =
            serde_json::from_str(&json).map_err(|error| JobsError::Storage(error.to_string()))?;
        validate_owner_copy(&value)?;
        Ok(Self { json, value })
    }
    /// What the receipt door (`GET /api/stations/claims/{request}`,
    /// backlog 614c2bb7) answered: the stored original, or `None` when the
    /// store holds nothing for the request. Only the door's own 404, a JSON
    /// body naming this request with an explicitly present null receipt,
    /// says nothing is held. A bare 404 is a server without the door, and
    /// an error body naming the request would otherwise end it, because
    /// serde_json reads a missing member as null (review a5cd0260).
    pub fn from_door(request: uuid::Uuid, status: u16, body: &str) -> Result<Option<Self>, String> {
        match status {
            200 => {
                let receipt = Self::from_json(body.to_owned()).map_err(|error| {
                    format!("/api/stations/claims/{request} served no receipt: {error}")
                })?;
                if receipt["request_id"].as_str() != Some(request.to_string().as_str()) {
                    return Err("the receipt door returned an original for another request".into());
                }
                Ok(Some(receipt))
            }
            404 => {
                let answer: Value = serde_json::from_str(body).map_err(|_| {
                    format!(
                        "the receipt door answered 404 without its own body ({body}); is it served here?"
                    )
                })?;
                if answer["request_id"].as_str() != Some(request.to_string().as_str())
                    || answer.get("receipt") != Some(&Value::Null)
                {
                    return Err(format!(
                        "the receipt door's 404 names another request or a receipt: {body}"
                    ));
                }
                Ok(None)
            }
            other => Err(format!(
                "the receipt door for {request} answered {other}: {body}"
            )),
        }
    }
    pub fn json(&self) -> &str {
        &self.json
    }
    pub fn value(&self) -> &Value {
        &self.value
    }
    pub fn into_json(self) -> String {
        self.json
    }

    /// Whether this is the original of a pull that found the station
    /// empty (design ecc45bb1 Q1, item 2ae53ee2): a version-2 receipt
    /// whose outcome is `empty` and that names no packet, no claimed or
    /// refused step and no refusal. It is the only original that may name
    /// no packet, so the receipt door serves it to its actor without a
    /// packet's read scope. Any other receipt naming none is broken.
    pub fn is_empty_pull(&self) -> bool {
        self.value["version"] == 2
            && self.value["outcome"] == "empty"
            && ["selected", "claimed_step", "refused_step", "refusal"]
                .into_iter()
                .all(|key| self.value.get(key).is_none())
    }

    /// Return the ORIGINAL artifact only when current policy reaches every
    /// captured job binding. Never redact it or reinterpret it using today's rows.
    pub(crate) fn require_read_scope(&self, scope: &JobScope) -> Result<(), JobsError> {
        let check = |job: &Value| -> Result<(), JobsError> {
            let owner = job
                .get("owner_id")
                .and_then(Value::as_str)
                .ok_or_else(|| JobsError::Storage("copied job lacks owner binding".into()))?;
            let kind = job
                .pointer("/subject/subject_kind")
                .and_then(Value::as_str)
                .ok_or_else(|| JobsError::Storage("copied job lacks subject kind".into()))?;
            let id = job
                .pointer("/subject/id")
                .and_then(Value::as_str)
                .ok_or_else(|| JobsError::Storage("copied job lacks subject identity".into()))?;
            if !scope.admits_binding(owner, kind, id) {
                return Err(JobsError::SelectionConflict(
                    "original selection evidence is outside current read scope".into(),
                ));
            }
            Ok(())
        };
        let selected = self
            .pointer("/validated/job")
            .ok_or_else(|| JobsError::Storage("original selection lacks captured job".into()))?;
        check(selected)?;
        // Receipts before f999363f copied every open packet; receipts until
        // a8e91ac5 copied the packets that competed. Either copy is checked
        // binding by binding. Later receipts keep the head packet whole and
        // digest the rest, so they are checked by the scope every
        // competitor was admitted under.
        let population = self
            .pointer("/owner_consumption/competing_population")
            .or_else(|| self.pointer("/owner_consumption/open_population"));
        let digest = self.pointer("/owner_consumption/competitor_digest");
        match (population, digest) {
            (Some(Value::Array(rows)), None) => {
                for row in rows {
                    check(row.get(0).ok_or_else(|| {
                        JobsError::Storage("copied population row lacks job".into())
                    })?)?;
                }
            }
            (None, Some(digest)) => {
                check(
                    self.pointer("/owner_consumption/competing_head/0")
                        .ok_or_else(|| {
                            JobsError::Storage("digested selection lacks its head packet".into())
                        })?,
                )?;
                let count = digest.get("count").and_then(Value::as_u64).ok_or_else(|| {
                    JobsError::Storage("competitor digest lacks its count".into())
                })?;
                let evidence_beyond_head = self
                    .pointer("/owner_consumption/population_read")
                    .is_some_and(has_population_evidence_beyond_head);
                // The other competitors, skip counts, urgent withholding
                // and builder feed facts came from the population read
                // under `admitted_by`. Replay that evidence only to a
                // scope covering the same population.
                if count > 1 || evidence_beyond_head {
                    let admitted_by: JobScope =
                        serde_json::from_value(digest.get("admitted_by").cloned().ok_or_else(
                            || JobsError::Storage("competitor digest lacks its admission".into()),
                        )?)
                        .map_err(|error| JobsError::Storage(error.to_string()))?;
                    if !scope.covers(&admitted_by) {
                        return Err(JobsError::SelectionConflict(
                            "original selection population was read under a scope the current one does not cover".into(),
                        ));
                    }
                }
            }
            (_, None) if self["version"] == 1 => {} // Historical inline artifacts may lack this later observation.
            _ => {
                return Err(JobsError::Storage(
                    "v2 selection lacks complete population evidence".into(),
                ));
            }
        }
        // Counter inputs are copied outside the candidate's scoped population.
        // Older originals lack their bindings: only All can read them without
        // inventing those historical bindings from today's mutable job rows.
        // Only originals written before backlog 3e927996 retired the per-actor
        // run cap carry either path; a fresh receipt carries neither, and the
        // replay of an old one is still held to the reader's scope here.
        if *scope != JobScope::All {
            for path in [
                "/owner_consumption/run_population/rows",
                "/owner_consumption/concurrency/runs",
            ] {
                if let Some(rows) = self.pointer(path) {
                    let rows = rows.as_array().ok_or_else(|| {
                        JobsError::SelectionConflict(
                            "original counter population lacks readable job bindings".into(),
                        )
                    })?;
                    for row in rows {
                        check(row).map_err(|_| JobsError::SelectionConflict(
                            "original counter evidence is outside current read scope or lacks its historical job binding".into()))?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Verify only conservation of the copied artifact, never present authority.
/// Historical receipts without either field remain historical receipts.
fn validate_owner_copy(value: &Value) -> Result<(), JobsError> {
    validate_owner_copy_before(value, None)
}
fn validate_owner_copy_before(
    value: &Value,
    deadline: Option<tokio::time::Instant>,
) -> Result<(), JobsError> {
    match (
        value.get("owner_consumption"),
        value.get("owner_consumption_hash"),
    ) {
        (None, None) => Ok(()),
        (Some(artifact), Some(digest)) => {
            let actual = crate::selection_serialization::canonical_hash(artifact, deadline)?;
            if artifact.get("version").and_then(Value::as_u64) != Some(1)
                || digest.as_str() != Some(actual.as_str())
            {
                return Err(JobsError::Storage(
                    "station owner consumption disagrees with its copied artifact".into(),
                ));
            }
            Ok(())
        }
        _ => Err(JobsError::Storage(
            "station owner consumption copy or digest unavailable".into(),
        )),
    }
}

impl std::ops::Deref for SelectionReceipt {
    type Target = Value;
    fn deref(&self) -> &Value {
        &self.value
    }
}

impl serde::Serialize for SelectionReceipt {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.value.serialize(serializer)
    }
}

#[derive(Clone)]
pub struct SelectionContext {
    pub native_authority: Option<std::sync::Arc<NativeAuthorityObservation>>,
    pub actor_observation: Option<ActorSelectionObservation>,
    pub prepared_policy: Option<std::sync::Arc<PolicySelectionObservation>>,
    pub definition_fence: Option<std::sync::Arc<dyn SelectionFence>>,
    pub request_id: uuid::Uuid,
    pub station: StationSpec,
    pub scope: JobScope,
    pub active_workflows: BTreeMap<String, WorkflowSpec>,
    pub tree_selection: Option<TreeSelection>,
    pub validated_job: Job,
    pub validated_step: Step,
}

/// Copied preparation inputs, bound to the opaque constructor that actually
/// read them. These rows are observations; only a fresh transaction consumes
/// their real writers and re-evaluates authority at commit dispatch.
#[derive(Clone)]
pub struct NativeAuthorityObservation {
    pub(crate) store_identity: std::sync::Arc<()>,
    pub(crate) request_id: uuid::Uuid,
    pub(crate) station_name: String,
    pub(crate) ingress: AuthenticatedSelectionIngress,
    pub(crate) user: boss_policy_client::User,
    pub(crate) agents: Vec<crate::agents::AgentRow>,
    pub(crate) automations: Vec<crate::agents::automations::AutomationActor>,
    pub(crate) rules: Vec<boss_policy_client::PolicyRule>,
    pub(crate) overrides: Vec<boss_policy_client::UserOverride>,
    pub(crate) observed_at: chrono::DateTime<chrono::Utc>,
    pub(crate) scope: JobScope,
    pub(crate) budget_hour: Option<Value>,
    /// The open packets preparation read, for the claim to check by row
    /// version under its locks instead of loading them all again. Never an
    /// authority: without it the claim loads the whole population.
    pub(crate) population: Option<std::sync::Arc<crate::selection_population::PreparedPopulation>>,
}
impl NativeAuthorityObservation {
    pub(crate) fn pull_executor(&self) -> PullExecutor {
        PullExecutor::from_user(
            &self.user,
            self.agents
                .iter()
                .find(|row| row.id == self.user.id || row.aliases.contains(&self.user.id)),
        )
    }
    pub(crate) fn prepared_inputs(&self) -> Value {
        serde_json::json!({"request_id":self.request_id,"station":self.station_name,
            "user":self.user,"agents":self.agents,"automations":self.automations,
            "rules":self.rules,"overrides":self.overrides,"observed_at":self.observed_at})
    }
    pub(crate) fn budget_hour_observation(&self, context: &SelectionContext) -> Value {
        let resolved = crate::agent_spec::resolved(
            &context.validated_step,
            context.active_workflows.get(&context.validated_job.kind),
        );
        let required = !self.agents.is_empty()
            && resolved
                .metadata
                .get(crate::agent_spec::BUDGET_KEY)
                .and_then(Value::as_f64)
                .is_some();
        self.budget_hour.clone().unwrap_or_else(|| {
            if required {
                serde_json::json!({"status":"unknown", "reason":"native preflight supplied no historical advisory reading",
                    "actor_inputs":self.agents,"observed_at":null,"inputs":null})
            } else {
                serde_json::json!({"status":"not_required","reason":"no registered agent or declared step budget",
                    "actor_inputs":self.agents,"observed_at":self.observed_at})
            }
        })
    }
    /// A prepared native decision is only preflight. The same actual rows and
    /// expiry are consumed again under their writer locks before COMMIT.
    pub(crate) fn policy_decision(
        &self,
        action: boss_policy_client::Action,
        resource: &boss_policy_client::Resource,
    ) -> boss_policy_client::Decision {
        let id = boss_policy_client::types::rule_id(&self.user.role, resource, action);
        boss_policy_client::engine::evaluate_snapshot(
            &self.user,
            action,
            resource,
            &self.overrides,
            self.rules.iter().find(|row| row.id == id),
            boss_policy_client::engine::expiry_now(),
        )
        .0
    }
}

/// A native read consumes current registry/policy owners, independently of
/// fresh mutation authority so an original receipt survives Update retirement.
pub struct NativeSelectionRead {
    pub user: boss_policy_client::User,
    pub scope: JobScope,
    pub original: Option<SelectionReceipt>,
}

pub(crate) fn actor_inputs(
    agents: Vec<crate::agents::AgentRow>,
    automations: Vec<crate::agents::automations::AutomationActor>,
    actor: &str,
) -> (
    Vec<crate::agents::AgentRow>,
    Vec<crate::agents::automations::AutomationActor>,
) {
    let matching: Vec<_> = agents
        .into_iter()
        .filter(|row| row.id == actor || row.aliases.iter().any(|alias| alias == actor))
        .collect();
    let automation = if matching.is_empty() {
        crate::agents::automations::row_of_record(&automations, actor)
            .cloned()
            .into_iter()
            .collect()
    } else {
        Vec::new()
    };
    (matching, automation)
}

pub(crate) fn native_user(
    ingress: &AuthenticatedSelectionIngress,
    agents: &[crate::agents::AgentRow],
    automations: &[crate::agents::automations::AutomationActor],
) -> Result<boss_policy_client::User, JobsError> {
    let mut user = boss_policy_client::User::anonymous();
    user.id = ingress.actor_id().to_string();
    if let Some(row) = agents
        .iter()
        .find(|row| row.id == user.id || row.aliases.contains(&user.id))
    {
        user.role = row.role.clone().ok_or_else(|| {
            JobsError::SelectionConflict("native authenticated actor holds no role".into())
        })?;
        user.department = row.department.clone();
    } else if let Some(row) = crate::agents::automations::row_of_record(automations, &user.id) {
        user.role = row.role.clone();
    } else {
        return Err(JobsError::SelectionConflict(
            "native authenticated actor registry row unavailable".into(),
        ));
    }
    // Only the authenticated ingress identity and current owner rows supply grants.
    Ok(user)
}

#[derive(Clone)]
pub struct ActorSelectionObservation {
    pub owner: std::sync::Arc<dyn crate::agents::AgentsRegistry>,
    pub holder: String,
    pub row: Option<crate::agents::AgentRow>,
    pub requested_user: Value,
}

impl ActorSelectionObservation {
    fn lock_verified(
        &self,
    ) -> Result<Box<dyn crate::agents::port::AgentSelectionRows + '_>, JobsError> {
        let guard = self
            .owner
            .lock_selection_rows()
            .map_err(|error| JobsError::SelectionConflict(error.to_string()))?;
        let current = guard
            .rows()
            .iter()
            .find(|row| row.id == self.holder || row.aliases.contains(&self.holder));
        if current != self.row.as_ref() {
            return Err(JobsError::SelectionConflict(
                "agent capability observation changed before selection commit".into(),
            ));
        }
        Ok(guard)
    }
}

/// An acquired local owner boundary. Acquisition refuses before effects;
/// guard destruction cannot run a second commit or turn a commit into failure.
pub trait SelectionGuard {
    /// Validate expiring authority under held owners at the actual commit door.
    fn verify_at_commit(&self) -> Result<Value, JobsError>;
}

pub trait SelectionFence: Send + Sync {
    fn try_lock_verified<'a>(
        &'a self,
        context: &'a SelectionContext,
        actor: &str,
        at: chrono::DateTime<chrono::Utc>,
    ) -> Result<Option<Box<dyn SelectionGuard + 'a>>, JobsError> {
        let _ = (context, actor, at);
        Err(JobsError::Storage(
            "selection owner has no nonblocking acquisition".into(),
        ))
    }
    fn lock_verified<'a>(
        &'a self,
        context: &'a SelectionContext,
        actor: &str,
        at: chrono::DateTime<chrono::Utc>,
    ) -> Result<Box<dyn SelectionGuard + 'a>, JobsError>;
}

#[derive(Clone)]
pub struct PolicySelectionObservation {
    owner: std::sync::Arc<dyn boss_policy_client::PolicyClient>,
    user: boss_policy_client::User,
    expected: boss_policy_client::Decision,
    request_id: uuid::Uuid,
    rules: Vec<boss_policy_client::PolicyRule>,
    overrides: Vec<boss_policy_client::UserOverride>,
    observed_at: chrono::DateTime<chrono::Utc>,
    read_decision: boss_policy_client::Decision,
    read_predicate: boss_policy_client::Predicate,
}

impl PolicySelectionObservation {
    pub(crate) fn from_native(
        owner: std::sync::Arc<dyn boss_policy_client::PolicyClient>,
        native: &NativeAuthorityObservation,
    ) -> Result<Self, JobsError> {
        let control = boss_policy_client::controls::UPDATE_STEP;
        let resource = control.resource();
        let action = control.action();
        let id = boss_policy_client::types::rule_id(&native.user.role, &resource, action);
        let (expected, _) = boss_policy_client::engine::evaluate_snapshot(
            &native.user,
            action,
            &resource,
            &native.overrides,
            native.rules.iter().find(|rule| rule.id == id),
            native.observed_at,
        );
        let control = boss_policy_client::controls::READ_JOB;
        let resource = control.resource();
        let action = control.action();
        let id = boss_policy_client::types::rule_id(&native.user.role, &resource, action);
        let (read_decision, _) = boss_policy_client::engine::evaluate_snapshot(
            &native.user,
            action,
            &resource,
            &native.overrides,
            native.rules.iter().find(|rule| rule.id == id),
            native.observed_at,
        );
        let read_predicate = match &read_decision {
            boss_policy_client::Decision::Allow { scope } => {
                boss_policy_client::predicates::scope_to_predicate(scope, &native.user)
            }
            boss_policy_client::Decision::Deny { .. } => boss_policy_client::Predicate::None,
        };
        if JobScope::from_predicate(&native.user, &read_predicate) != native.scope {
            return Err(JobsError::SelectionConflict(
                "native preparation disagrees with its copied read scope".into(),
            ));
        }
        Ok(Self {
            owner,
            user: native.user.clone(),
            expected,
            request_id: native.request_id,
            rules: native.rules.clone(),
            overrides: native.overrides.clone(),
            observed_at: native.observed_at,
            read_decision,
            read_predicate,
        })
    }
    pub fn matches_preflight(
        &self,
        owner: &std::sync::Arc<dyn boss_policy_client::PolicyClient>,
        user: &boss_policy_client::User,
        expected: &boss_policy_client::Decision,
        request_id: uuid::Uuid,
    ) -> bool {
        std::sync::Arc::ptr_eq(&self.owner, owner)
            && &self.user == user
            && &self.expected == expected
            && self.request_id == request_id
    }

    /// Capture actual complete inputs under the SAME native writer owner;
    /// this is not a cached transport response or a digest authority.
    pub fn prepare(
        owner: std::sync::Arc<dyn boss_policy_client::PolicyClient>,
        user: boss_policy_client::User,
        request_id: uuid::Uuid,
    ) -> Result<Self, JobsError> {
        let rows = owner
            .lock_selection_rows()
            .map_err(|error| JobsError::SelectionConflict(error.to_string()))?;
        let at = boss_policy_client::engine::expiry_now();
        let control = boss_policy_client::controls::UPDATE_STEP;
        let resource = control.resource();
        let action = control.action();
        let id = boss_policy_client::types::rule_id(&user.role, &resource, action);
        let rule = rows.rules().iter().find(|rule| rule.id == id);
        let (expected, _) = boss_policy_client::engine::evaluate_snapshot(
            &user,
            action,
            &resource,
            rows.overrides(),
            rule,
            at,
        );
        let read_control = boss_policy_client::controls::READ_JOB;
        let read_resource = read_control.resource();
        let read_action = read_control.action();
        let read_id = boss_policy_client::types::rule_id(&user.role, &read_resource, read_action);
        let read_rule = rows.rules().iter().find(|rule| rule.id == read_id);
        let (read_decision, _) = boss_policy_client::engine::evaluate_snapshot(
            &user,
            read_action,
            &read_resource,
            rows.overrides(),
            read_rule,
            at,
        );
        let read_predicate = match &read_decision {
            boss_policy_client::Decision::Allow { scope } => {
                boss_policy_client::predicates::scope_to_predicate(scope, &user)
            }
            boss_policy_client::Decision::Deny { .. } => boss_policy_client::Predicate::None,
        };
        let rules = rows
            .rules()
            .iter()
            .filter(|rule| rule.role == user.role)
            .cloned()
            .collect();
        let overrides = rows
            .overrides()
            .iter()
            .filter(|row| row.user_id == user.id)
            .cloned()
            .collect();
        drop(rows);
        Ok(Self {
            owner,
            user,
            expected,
            request_id,
            rules,
            overrides,
            observed_at: at,
            read_decision,
            read_predicate,
        })
    }
}

pub struct RegistrySelectionFence {
    pub workflows: std::sync::Arc<dyn crate::registry::WorkflowRegistry>,
    pub stations: std::sync::Arc<dyn crate::stations::StationRegistry>,
    pub policy: std::sync::Arc<PolicySelectionObservation>,
}

struct RegistrySelectionGuard<'a> {
    _workflow: Box<dyn crate::registry::WorkflowSelectionRows + 'a>,
    _station: Box<dyn crate::stations::StationSelectionRows + 'a>,
    _actor: Box<dyn crate::agents::port::AgentSelectionRows + 'a>,
    _policy: Box<dyn boss_policy_client::port::PolicySelectionRows + 'a>,
    observation: &'a PolicySelectionObservation,
    scope: &'a JobScope,
    actor_observation: &'a ActorSelectionObservation,
    native_actor: Option<&'a NativeAuthorityObservation>,
    tree: Option<&'a TreeSelection>,
}
impl SelectionGuard for RegistrySelectionGuard<'_> {
    fn verify_at_commit(&self) -> Result<Value, JobsError> {
        verify_native_actor(self.native_actor, &*self._actor)?;
        let policy = validate_policy(
            self.observation,
            &*self._policy,
            self.scope,
            boss_policy_client::engine::expiry_now(),
        )?;
        let actor = self._actor.rows().iter().find(|row| {
            row.id == self.actor_observation.holder
                || row.aliases.contains(&self.actor_observation.holder)
        });
        let pinned = self
            .tree
            .iter()
            .flat_map(|tree| &tree.inputs.protocols)
            .map(|row| {
                self._workflow
                    .version(&row.kind, row.version)
                    .ok_or_else(|| {
                        JobsError::SelectionConflict(
                            "pinned protocol owner disappeared before commit".into(),
                        )
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(serde_json::json!({
            "version": 1,
            "method": "native owner writer guards held through repository commit",
            "actor": {"holder": self.actor_observation.holder, "row": actor, "automation": crate::agents::automations::row_of_record(self._actor.automations(), &self.actor_observation.holder), "requested_user": self.actor_observation.requested_user},
            "definitions": {"workflows": self._workflow.rows(), "stations": self._station.rows(), "pinned_protocols": pinned},
            "policy": policy,
        }))
    }
}

impl SelectionFence for RegistrySelectionFence {
    fn try_lock_verified<'a>(
        &'a self,
        context: &'a SelectionContext,
        actor: &str,
        at: chrono::DateTime<chrono::Utc>,
    ) -> Result<Option<Box<dyn SelectionGuard + 'a>>, JobsError> {
        if self.policy.request_id != context.request_id {
            return Err(JobsError::SelectionConflict(
                "prepared policy request identity changed".into(),
            ));
        }
        let Some(workflow) = self.workflows.try_lock_active_selection_rows()? else {
            return Ok(None);
        };
        let Some(station) = self.stations.try_lock_active_selection_rows()? else {
            return Ok(None);
        };
        validate_definitions(context, workflow.rows(), station.rows(), actor, at)?;
        validate_guarded_tree_protocols(context, &*workflow)?;
        let observation = context.actor_observation.as_ref().ok_or_else(|| {
            JobsError::SelectionConflict("selection actor owner witness unavailable".into())
        })?;
        let Some(actor) = observation
            .owner
            .try_lock_selection_rows()
            .map_err(|error| JobsError::SelectionConflict(error.to_string()))?
        else {
            return Ok(None);
        };
        let current = actor
            .rows()
            .iter()
            .find(|row| row.id == observation.holder || row.aliases.contains(&observation.holder));
        if current != observation.row.as_ref() {
            return Err(JobsError::SelectionConflict(
                "agent capability observation changed before selection commit".into(),
            ));
        }
        if let Some(tree) = &context.tree_selection
            && tree.executor != PullExecutor::from_user(&self.policy.user, current)
        {
            return Err(JobsError::SelectionConflict(
                "tree executor inputs changed before selection commit".into(),
            ));
        }
        verify_native_actor(context.native_authority.as_deref(), &*actor)?;
        let Some(policy) = self
            .policy
            .owner
            .try_lock_selection_rows()
            .map_err(|error| JobsError::SelectionConflict(error.to_string()))?
        else {
            return Ok(None);
        };
        validate_policy(
            &self.policy,
            &*policy,
            &context.scope,
            boss_policy_client::engine::expiry_now(),
        )?;
        Ok(Some(Box::new(RegistrySelectionGuard {
            _workflow: workflow,
            _station: station,
            _actor: actor,
            _policy: policy,
            observation: &self.policy,
            scope: &context.scope,
            actor_observation: observation,
            native_actor: context.native_authority.as_deref(),
            tree: context.tree_selection.as_ref(),
        })))
    }
    fn lock_verified<'a>(
        &'a self,
        context: &'a SelectionContext,
        actor: &str,
        at: chrono::DateTime<chrono::Utc>,
    ) -> Result<Box<dyn SelectionGuard + 'a>, JobsError> {
        if self.policy.request_id != context.request_id {
            return Err(JobsError::SelectionConflict(
                "prepared policy request identity changed".into(),
            ));
        }
        let workflow = self.workflows.lock_active_selection_rows()?;
        let station = self.stations.lock_active_selection_rows()?;
        validate_definitions(context, workflow.rows(), station.rows(), actor, at)?;
        validate_guarded_tree_protocols(context, &*workflow)?;
        let observation = context.actor_observation.as_ref().ok_or_else(|| {
            JobsError::SelectionConflict("selection actor owner witness unavailable".into())
        })?;
        let actor = observation.lock_verified()?;
        let current = actor
            .rows()
            .iter()
            .find(|row| row.id == observation.holder || row.aliases.contains(&observation.holder));
        if let Some(tree) = &context.tree_selection
            && tree.executor != PullExecutor::from_user(&self.policy.user, current)
        {
            return Err(JobsError::SelectionConflict(
                "tree executor inputs changed before selection commit".into(),
            ));
        }
        verify_native_actor(context.native_authority.as_deref(), &*actor)?;
        let policy = self
            .policy
            .owner
            .lock_selection_rows()
            .map_err(|error| JobsError::SelectionConflict(error.to_string()))?;
        validate_policy(
            &self.policy,
            &*policy,
            &context.scope,
            boss_policy_client::engine::expiry_now(),
        )?;
        Ok(Box::new(RegistrySelectionGuard {
            _workflow: workflow,
            _station: station,
            _actor: actor,
            _policy: policy,
            observation: &self.policy,
            scope: &context.scope,
            actor_observation: observation,
            native_actor: context.native_authority.as_deref(),
            tree: context.tree_selection.as_ref(),
        }))
    }
}

fn verify_native_actor(
    observation: Option<&NativeAuthorityObservation>,
    owner: &dyn crate::agents::port::AgentSelectionRows,
) -> Result<(), JobsError> {
    if let Some(observation) = observation {
        let (agents, automations) = actor_inputs(
            owner.rows().to_vec(),
            owner.automations().to_vec(),
            observation.ingress.actor_id(),
        );
        if agents != observation.agents
            || automations != observation.automations
            || native_user(&observation.ingress, &agents, &automations)? != observation.user
        {
            return Err(JobsError::SelectionConflict(
                "native actor owner observation changed before selection commit".into(),
            ));
        }
    }
    Ok(())
}

fn validate_policy(
    observation: &PolicySelectionObservation,
    rows: &dyn boss_policy_client::port::PolicySelectionRows,
    scope: &JobScope,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Value, JobsError> {
    if JobScope::from_predicate(&observation.user, &observation.read_predicate) != *scope {
        return Err(JobsError::SelectionConflict(
            "prepared native read scope differs from selection input".into(),
        ));
    }
    let rules: Vec<_> = rows
        .rules()
        .iter()
        .filter(|rule| rule.role == observation.user.role)
        .cloned()
        .collect();
    let overrides: Vec<_> = rows
        .overrides()
        .iter()
        .filter(|row| row.user_id == observation.user.id)
        .cloned()
        .collect();
    if rules != observation.rules || overrides != observation.overrides {
        return Err(JobsError::SelectionConflict(
            "prepared policy inputs changed before native commit".into(),
        ));
    }
    let control = boss_policy_client::controls::UPDATE_STEP;
    let resource = control.resource();
    let action = control.action();
    let id = boss_policy_client::types::rule_id(&observation.user.role, &resource, action);
    let rule = rows.rules().iter().find(|rule| rule.id == id);
    let (decision, update_expiry) = boss_policy_client::engine::evaluate_snapshot(
        &observation.user,
        action,
        &resource,
        rows.overrides(),
        rule,
        now,
    );
    if decision != observation.expected {
        return Err(JobsError::SelectionConflict(
            "policy authorization changed before selection commit".into(),
        ));
    }
    let read_control = boss_policy_client::controls::READ_JOB;
    let read_resource = read_control.resource();
    let read_action = read_control.action();
    let read_id =
        boss_policy_client::types::rule_id(&observation.user.role, &read_resource, read_action);
    let read_rule = rows.rules().iter().find(|rule| rule.id == read_id);
    let (read_decision, read_expiry) = boss_policy_client::engine::evaluate_snapshot(
        &observation.user,
        read_action,
        &read_resource,
        rows.overrides(),
        read_rule,
        now,
    );
    let predicate = match &read_decision {
        boss_policy_client::Decision::Allow { scope } => {
            boss_policy_client::predicates::scope_to_predicate(scope, &observation.user)
        }
        boss_policy_client::Decision::Deny { .. } => boss_policy_client::Predicate::None,
    };
    if crate::port::JobScope::from_predicate(&observation.user, &predicate) != *scope {
        return Err(JobsError::SelectionConflict(
            "policy read scope changed before selection commit".into(),
        ));
    }
    Ok(serde_json::json!({
        "prepared_inputs": {
            "request_id": observation.request_id, "user": observation.user,
            "rules": observation.rules, "overrides": observation.overrides, "observed_at": observation.observed_at,
            "source_binding": "same native PolicyClient owner instance; actual writer guard",
            "queries": [
                {"action": "read", "resource": "job", "decision": observation.read_decision, "predicate": observation.read_predicate},
                {"action": "update", "resource": "step", "decision": observation.expected},
            ],
        },
        "user": observation.user,
        "prepared_update": observation.expected,
        "prepared_read_scope": scope,
        "rules": rules, "overrides": overrides,
        "linearized_at": now,
        "consumed_update": decision, "update_expires_at": update_expiry,
        "consumed_read": read_decision, "read_expires_at": read_expiry,
        "consumed_read_predicate": predicate,
    }))
}

pub fn validate_definitions(
    context: &SelectionContext,
    workflows: &[WorkflowSpec],
    stations: &[StationSpec],
    actor: &str,
    at: chrono::DateTime<chrono::Utc>,
) -> Result<(), JobsError> {
    if let Some(tree) = &context.tree_selection {
        let mut expected = tree.inputs.stations.clone();
        let mut consumed = stations.to_vec();
        expected.sort_by(|a, b| a.name.cmp(&b.name));
        consumed.sort_by(|a, b| a.name.cmp(&b.name));
        if expected.len() != consumed.len()
            || !expected
                .iter()
                .zip(&consumed)
                .all(|(a, b)| same_definition(a, b))
        {
            return Err(JobsError::SelectionConflict(
                "station tree definitions changed after selection preparation".into(),
            ));
        }
    }
    let mut active = BTreeMap::new();
    for workflow in workflows {
        if active
            .insert(workflow.kind.clone(), workflow.clone())
            .is_some()
        {
            return Err(JobsError::SelectionConflict(
                "duplicate active workflow definition".into(),
            ));
        }
    }
    if active != context.active_workflows {
        return Err(JobsError::SelectionConflict(
            "workflow definitions changed after claim validation".into(),
        ));
    }
    let mut authored = BTreeMap::new();
    for station in stations {
        if authored
            .insert(station.name.clone(), station.clone())
            .is_some()
        {
            return Err(JobsError::SelectionConflict(
                "duplicate active station definition".into(),
            ));
        }
    }
    if let Some(station) = authored.get(&context.station.name) {
        return if station.bind_self(Some(actor)).as_ref() == Some(&context.station) {
            Ok(())
        } else {
            Err(JobsError::SelectionConflict(
                "authored station observation changed after claim validation".into(),
            ))
        };
    }
    let names: Vec<_> = authored.keys().cloned().collect();
    for station in crate::station_projection::derived_stations(workflows, &names, at) {
        authored.insert(station.name.clone(), station);
    }
    let effective = authored
        .get(&context.station.name)
        .and_then(|station| station.bind_self(Some(actor)));
    if !effective
        .as_ref()
        .is_some_and(|station| same_definition(station, &context.station))
    {
        return Err(JobsError::SelectionConflict(
            "station definition changed after claim validation".into(),
        ));
    }
    Ok(())
}

/// Definition observations needed to route steps through a declared tree.
/// Pinned protocols locate work; active protocols resolve unprojected agent
/// blocks. They are different inputs and neither substitutes for the other.
pub(crate) fn validate_tree_protocols(
    context: &SelectionContext,
    consumed: &[WorkflowSpec],
) -> Result<(), JobsError> {
    let Some(tree) = &context.tree_selection else {
        return Ok(());
    };
    let mut expected: Vec<_> = tree.inputs.protocols.iter().collect();
    let mut consumed: Vec<_> = consumed.iter().collect();
    expected.sort_by(|a, b| (&a.kind, a.version).cmp(&(&b.kind, b.version)));
    consumed.sort_by(|a, b| (&a.kind, a.version).cmp(&(&b.kind, b.version)));
    if expected != consumed {
        return Err(JobsError::SelectionConflict(
            "pinned protocol inputs changed after tree selection preparation".into(),
        ));
    }
    Ok(())
}

fn validate_guarded_tree_protocols(
    context: &SelectionContext,
    guard: &dyn crate::registry::WorkflowSelectionRows,
) -> Result<(), JobsError> {
    let Some(tree) = &context.tree_selection else {
        return Ok(());
    };
    let consumed = tree
        .inputs
        .protocols
        .iter()
        .map(|row| {
            guard
                .version(&row.kind, row.version)
                .cloned()
                .ok_or_else(|| {
                    JobsError::SelectionConflict(format!(
                        "pinned protocol {}@v{} has no consumed writer owner",
                        row.kind, row.version,
                    ))
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    validate_tree_protocols(context, &consumed)
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct TreePullInputs {
    pub stations: Vec<StationSpec>,
    pub protocols: Vec<WorkflowSpec>,
    /// Preparation's observation. The native transaction reads its own
    /// facts; adapters without those owners never use this to revalidate.
    #[serde(skip)]
    pub feed_stop: Option<crate::station_feed::ConfirmedPullStop>,
    /// The packets the pulling caller DECLINED in this request, because
    /// its own dispatch door refused each one after an earlier claim of
    /// this pull (backlog 96d3dd84): they do not compete for the head. The
    /// caller's door is the one judgement of why; this list only narrows
    /// what one request may take, it never admits a step the executor
    /// could not otherwise claim. Bounded by [`MAX_DECLINED`], and copied
    /// onto the receipt as `declined` so the narrowing is on the record.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub declined: BTreeSet<uuid::Uuid>,
}

/// The refusal of a claim whose packet no longer heads the station when the
/// claim reads the queue again: nothing was claimed, and only the read is out
/// of date. `boss dispatch --next` knows it by these words and asks once more
/// (backlog 7e95b4df).
pub const HEAD_MOVED: &str =
    "station head or validated claim shape changed; re-read before claiming";

/// How many packets one station pull may decline (backlog 96d3dd84): the
/// receipt copies the list, so it is bounded, and a pull that has passed
/// over this many carried packets stops and says so rather than walking
/// the whole queue one claim at a time.
pub const MAX_DECLINED: usize = 16;

/// Every additional input the tree selector uses must be consumed again
/// under the same owners as the legacy selector, before any claim commits.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct TreeSelection {
    pub inputs: TreePullInputs,
    pub executor: PullExecutor,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct PullExecutor {
    pub ids: Vec<String>,
    pub roles: Vec<String>,
    pub model: Option<String>,
    pub model_class: Option<String>,
    /// The agent of the run each car's `agent_run` names, by car id, when
    /// the selector read them (backlog 74515a2c, design efb0e44d car 1):
    /// `Some` judges a review by the car's latest editor, as the claim door
    /// does, so the pull never offers a step its door refuses. `None` for a
    /// reader that did not read the runs: `built_by` alone, as before.
    /// Not serialized: a fact the selector read, not part of who pulls.
    #[serde(skip)]
    pub run_agents: Option<std::collections::BTreeMap<String, String>>,
    /// The reviewers a standing CHANGES bars from its own repair, by the
    /// id of the build step the return left its note on, read as the claim
    /// door reads them (review 96385ebe). `None` for a return whose
    /// reviewers could not be read: the door refuses that step to every
    /// seat, so no pull is offered it. A step that is not here is barred
    /// to nobody. Not serialized, as `run_agents` is not.
    #[serde(skip)]
    pub repair_reviewers: std::collections::BTreeMap<String, Option<Vec<String>>>,
}

/// Two executors are the same PULLER when they name the same actor:
/// ids, roles and model. `run_agents` and `repair_reviewers` are facts the
/// selector read about the candidates, not who pulls, so the native and
/// policy commits that compare the selection's executor with the one they
/// re-derive from the actor (which reads neither) judge identity alone.
impl PartialEq for PullExecutor {
    fn eq(&self, other: &Self) -> bool {
        self.ids == other.ids
            && self.roles == other.roles
            && self.model == other.model
            && self.model_class == other.model_class
    }
}

impl PullExecutor {
    pub(crate) fn from_user(
        user: &boss_policy_client::User,
        agent: Option<&crate::agents::AgentRow>,
    ) -> Self {
        let mut ids = vec![user.id.clone()];
        let mut roles = vec![user.role.clone()];
        if let Some(agent) = agent {
            ids.push(agent.id.clone());
            ids.extend(agent.aliases.iter().cloned());
            roles.extend(agent.role.iter().cloned());
        }
        ids.sort();
        ids.dedup();
        // The acting spelling is the first id consumed by judge_holder.
        ids.retain(|id| id != &user.id);
        ids.insert(0, user.id.clone());
        roles.sort();
        roles.dedup();
        Self {
            ids,
            roles,
            model: agent.map(|row| row.default_model.clone()),
            model_class: agent.and_then(|row| row.model_class.clone()),
            run_agents: None,
            repair_reviewers: Default::default(),
        }
    }
    pub fn is(&self, holder: &str) -> bool {
        self.ids.iter().any(|id| id == holder)
    }

    /// The pull filter's authority and executor judgement. The claim door
    /// still consumes its own writer-fenced authority before committing.
    pub fn refusal(
        &self,
        metadata: &Value,
        assignee: Option<&str>,
        launch_model: &str,
        demand: &Result<Option<crate::step_executor::ExecutorDemand>, String>,
    ) -> Option<String> {
        self.refusal_for_reading(
            self.audience_reading(metadata, assignee),
            launch_model,
            demand,
        )
    }

    fn audience_reading<'a>(
        &self,
        metadata: &'a Value,
        assignee: Option<&str>,
    ) -> (Holder, Authority<'a>) {
        audience::reading(
            metadata,
            assignee,
            |holder| self.is(holder),
            |role| self.roles.iter().any(|held| held == role),
        )
    }

    fn refusal_for_reading(
        &self,
        (holder, authority): (Holder, Authority<'_>),
        launch_model: &str,
        demand: &Result<Option<crate::step_executor::ExecutorDemand>, String>,
    ) -> Option<String> {
        if let Authority::NotHeld(role) = authority
            && holder != Holder::Caller
        {
            let held = if self.roles.is_empty() {
                "no role".into()
            } else {
                self.roles.join(", ")
            };
            return Some(format!(
                "refused: needs role {role}, and the executor holds {held}"
            ));
        }
        match demand {
            Err(why) => Some(format!(
                "refused: its pinned executor declaration admits nobody ({why})"
            )),
            Ok(Some(demand)) => {
                use crate::step_executor::{Capability, ExecutorDemand, judge_holder};
                let holder = self.ids.first().map(String::as_str).unwrap_or_default();
                let verdict = judge_holder(demand, holder).and_then(|admitted| {
                    let found = match demand {
                        ExecutorDemand::Role(role) => Capability::Role {
                            holds: self.roles.iter().any(|held| held == role),
                        },
                        ExecutorDemand::Model(_) => Capability::Model {
                            class: self.model_class.clone(),
                            known: self.model_class.is_some(),
                        },
                        ExecutorDemand::Equipment(_) => Capability::Equipment(None),
                    };
                    admitted.judge(&found)
                });
                verdict.err().map(|refused| {
                    format!("refused: needs {}, and {}", refused.demanded, refused.found)
                })
            }
            Ok(None) => self
                .model
                .as_ref()
                .filter(|model| model.as_str() != launch_model)
                .map(|model| {
                    format!("refused: runs on {launch_model}, and the executor runs {model}")
                }),
        }
    }

    /// `protocol` is `None` for a version the registry does not hold: which
    /// executor or model it asks for is then unknown and rules nobody out,
    /// and only the step's own words can.
    fn takes(&self, job: &Job, step: &Step, protocol: Option<&WorkflowSpec>) -> bool {
        let reading = self.audience_reading(&step.metadata, step.assignee_id.as_deref());
        if reading.0 == Holder::Other {
            return false;
        }
        let Some(settings) = crate::agent_spec::projected(&step.metadata) else {
            return false;
        };
        // Only a registered robot has a model. Its dispatch would refuse
        // an unheld review after claiming it, repeatedly putting the same
        // step back at the head of its pull (backlog 68d70af5).
        if self.model.is_some()
            && crate::car::is_unheld_preboarding_review(
                &job.kind,
                step.spec_slug.as_deref(),
                &step.metadata,
            )
        {
            return false;
        }
        // Offered a repair its door refuses, a seat would end its pull on
        // the 403 and be handed the same step by the next one.
        match self.repair_reviewers.get(&step.id.to_string()) {
            Some(None) => return false,
            Some(Some(reviewers))
                if crate::eligibility::asked_for_this_repair(
                    reviewers,
                    self.ids.iter().map(String::as_str),
                ) =>
            {
                return false;
            }
            _ => {}
        }
        // The claim door's own judgement (design efb0e44d car 1): with the
        // runs read, the car's latest editor; without, `built_by` alone.
        let run = match &self.run_agents {
            Some(agents) => crate::eligibility::RunFact::Read(
                agents.get(&job.id.to_string()).map(String::as_str),
            ),
            None => crate::eligibility::RunFact::NotRead,
        };
        if crate::eligibility::review_refusal(job, step, run, |id| self.is(id)).is_some() {
            return false;
        }
        let Some(protocol) = protocol else {
            return reading.0 == Holder::Caller || !matches!(reading.1, Authority::NotHeld(_));
        };
        self.refusal_for_reading(
            reading,
            &settings.model,
            &crate::step_executor::demanded_by(protocol, step.spec_slug.as_deref()),
        )
        .is_none()
    }
}

/// PURE: the builder `job` records, when `step` asks for an independent
/// review (its agent block's `reviewer` profile) and `is` names that
/// builder — `None` for every other claim.
///
/// ONE PREDICATE, TWO DOORS (backlog 2b927025, design d32b58b7 step 3).
/// A review profile requires a judgement independent of the actor
/// recorded as the builder; this applies by the declared profile,
/// including a landed review, without naming a Workflow kind. The
/// station pull's filter ([`PullExecutor`]) skipped such a step, but the
/// claim door itself never asked, so a review reached its builder by
/// any claim that did not come through the pull: measured 2026-11-17,
/// about 20 reviews were nominated by hand to keep a car's builder off
/// its own review. The door now asks the same question of the holder,
/// so any seat may take a ready review except the one that built it.
///
/// `step` is read as resolved ([`crate::agent_spec::resolved`]): the
/// queue and the door agree on which steps are reviews.
///
/// Since design efb0e44d car 1 this is [`crate::eligibility::review_refusal`]
/// for a reader that holds only the car ([`RunFact::NotRead`]): `built_by`
/// alone. The claim door and the station pull read the car's run and judge
/// its latest editor.
///
/// [`RunFact::NotRead`]: crate::eligibility::RunFact::NotRead
pub fn reviews_its_own_build<'a>(
    job: &'a Job,
    step: &Step,
    is: impl Fn(&str) -> bool,
) -> Option<&'a str> {
    match crate::eligibility::review_refusal(job, step, crate::eligibility::RunFact::NotRead, is) {
        Some(crate::eligibility::NotOffered::IsLatestEditor(editor)) => Some(editor.actor),
        _ => None,
    }
}

/// The packets of a population however its reader holds them: its own, or
/// preparation's beside the few the claim loaded again (312c9917).
fn whole<'a, P: Borrow<Packet> + 'a>(packets: &'a [P]) -> impl Iterator<Item = &'a Packet> {
    packets.iter().map(Borrow::borrow)
}

/// Index the source items whose build a parked car carries, in the same
/// population that the claim transaction revalidates. Before a car has
/// parked, its unfinished build or gate can still need a builder.
type CarriedBuilds<'a> = BTreeMap<&'a str, Vec<&'a Job>>;

fn carried_builds<'a, P: Borrow<Packet> + 'a>(
    packets: &'a [P],
    scope: &JobScope,
) -> CarriedBuilds<'a> {
    let mut carried = CarriedBuilds::new();
    for (car, steps) in whole(packets) {
        if car.kind != crate::regions::CAR_KIND
            || car.status != JobStatus::Open
            || !scope.admits(car)
            || !steps.iter().any(|step| match step.spec_slug.as_deref() {
                Some(crate::car::GATE_SLUG) => step.status == StepStatus::Completed,
                Some(crate::car::REVIEW_SLUG) => {
                    matches!(
                        step.status,
                        StepStatus::Ready | StepStatus::Active | StepStatus::Completed
                    )
                }
                _ => false,
            })
        {
            continue;
        }
        let primary = car.metadata[crate::car::BACKLOG_ITEM].as_str();
        // A partial car leaves its item open, and carries its build only
        // when its builder said nothing more can be built until it lands
        // (backlog 88ae3d3c). A landed car stays open until it is proven,
        // so the merge, not the close, is what offers the item again.
        let waited_for = car.metadata[crate::car::PARTIAL_ITEM]
            .as_str()
            .filter(|_| car.metadata[crate::car::ITEM_WAITS] == Value::Bool(true))
            .filter(|_| !crate::car::is_landed(&serde_json::json!({ "metadata": &car.metadata })));
        let additional = car.metadata[crate::car::ALSO_ANSWERS]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str);
        for item in primary.into_iter().chain(waited_for).chain(additional) {
            carried.entry(item).or_default().push(car);
        }
    }
    carried
}

/// A parked car suppresses a fresh build, but an explicit returned build
/// can still repair the car that returned it. Match its current head or
/// dock gate so an older return cannot reopen a newer green.
fn carried_build_waits(carried: &CarriedBuilds<'_>, job: &Job, step: &Step) -> bool {
    if job.kind != "backlog-item" || step.spec_slug.as_deref() != Some(crate::car::BUILD_SLUG) {
        return false;
    }
    carried
        .get(job.id.to_string().as_str())
        .is_some_and(|cars| !cars.iter().any(|car| current_car_return(car, step)))
}

fn current_car_return(car: &Job, build: &Step) -> bool {
    if rides_a_train(car) {
        return false;
    }
    let id = car.id.to_string();
    let changes = &build.metadata[crate::station_queue::RETURNED_FOR_CHANGES];
    let current_changes = changes["car"].as_str() == Some(id.as_str())
        && changes["head"].as_str().is_some_and(|head| {
            // Prepared selections carry full job metadata and narrow
            // active review steps. Use the green's car-level head here
            // so preparation and locked revalidation agree.
            let receipt = car
                .metadata
                .get("regate_receipt")
                .and_then(crate::car::parse_receipt);
            let current = receipt
                .as_ref()
                .and_then(|receipt| receipt["head"].as_str())
                .or_else(|| {
                    car.metadata[crate::car_editor::EDITORS]
                        .as_array()
                        .and_then(|editors| editors.last())
                        .and_then(|editor| editor["sha"].as_str())
                });
            // An older car may lack a car-level head. Leave its recorded
            // return eligible for the dispatch door's exact-head check.
            current.is_none_or(|current| {
                crate::car_release::reviewed_head_matches(current, head) != Some(false)
            })
        });
    let stamp = &car.metadata[crate::dock_red::BASE_REGATE];
    let red = &build.metadata[crate::station_queue::RETURNED_FOR_RED];
    let returned_red = red["car"].as_str() == Some(id.as_str())
        && crate::dock_red::regate_red(&car.metadata).is_some_and(|current| {
            current.returned
                && stamp["head"].as_str() == Some(current.head.as_str())
                && red["gate_run"]["id"].as_str() == Some(current.gate_run.as_str())
        });
    // Only the dispatch door can check the recorded conflict against
    // the two live forge refs. Leave it eligible for that check.
    current_changes || returned_red || stamp["conflict"].is_object()
}

/// The ranks lent over the whole population a pull reads
/// ([`crate::lent_rank`]): what waits competes for no head, and still
/// lends its rank to what it waits on.
fn lent_over<P: Borrow<Packet>>(packets: &[P]) -> LentRanks {
    LentRanks::over(whole(packets).map(|(job, _)| job))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn head_in_tree<P: Borrow<Packet>>(
    station: &StationSpec,
    scope: &JobScope,
    active: &BTreeMap<String, WorkflowSpec>,
    packets: &[P],
    inputs: &TreePullInputs,
    executor: &PullExecutor,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<(Job, Step)>, JobsError> {
    let population = competitors_in_tree(
        station,
        scope,
        active,
        packets,
        inputs,
        executor,
        now,
        inputs.feed_stop.is_some(),
    )?;
    // Judged before the unavailable pins: this queue is known not to be
    // empty, so nothing is left for them to put in doubt.
    if population.eligible.is_empty()
        && let Some(work) = population.withheld
    {
        return Err(JobsError::WithheldForUrgent(
            crate::urgent_first::WithheldPull {
                station: station.name.clone(),
                work,
            },
        ));
    }
    let skipped = &population.unavailable_pins;
    if population.eligible.is_empty() && skipped.count > 0 {
        let omission = if skipped.names_omitted {
            " (some names omitted)"
        } else {
            ""
        };
        return Err(JobsError::SelectionConflict(format!(
            "no eligible packet at {}; cannot establish an empty queue: {} scoped packets have unavailable exact protocol pins {:?}{omission}",
            station.name,
            skipped.count,
            skipped.names(),
        )));
    }
    Ok(population.eligible.into_iter().next())
}

struct SelectionPopulation<'a> {
    eligible: Vec<(Job, Step)>,
    unavailable_pins: UnavailablePins<'a>,
    /// What urgent-first took out of `eligible` ([`urgent_first`]).
    withheld: Option<crate::urgent_first::Withheld>,
}

// Bound both the sample and the bytes copied per name. An omitted name
// still counts toward the total, and the receipt says the sample is partial.
const MAX_UNAVAILABLE_PIN_NAMES: usize = 8;
const MAX_UNAVAILABLE_PIN_KIND_BYTES: usize = 128;

#[derive(Default)]
struct UnavailablePins<'a> {
    count: usize,
    sample: BTreeSet<(&'a str, i32)>,
    names_omitted: bool,
}

impl<'a> UnavailablePins<'a> {
    fn record(&mut self, job: &'a Job) {
        self.count += 1;
        if job.kind.len() > MAX_UNAVAILABLE_PIN_KIND_BYTES {
            self.names_omitted = true;
            return;
        }
        self.sample
            .insert((job.kind.as_str(), job.workflow_version));
        if self.sample.len() > MAX_UNAVAILABLE_PIN_NAMES {
            // Keep the same sample regardless of the packet read order.
            self.sample.pop_last();
            self.names_omitted = true;
        }
    }

    fn names(&self) -> Vec<String> {
        self.sample
            .iter()
            .map(|(kind, version)| format!("{kind}@v{version}"))
            .collect()
    }
}

/// Every packet that competed for the head of a tree pull, in queue
/// order, each with the step it would have claimed. Capture scoped packets
/// whose exact pins are unavailable and whose routing therefore cannot be
/// judged.
#[allow(clippy::too_many_arguments)]
fn competitors_in_tree<'a, P: Borrow<Packet>>(
    station: &StationSpec,
    scope: &JobScope,
    active: &BTreeMap<String, WorkflowSpec>,
    packets: &'a [P],
    inputs: &TreePullInputs,
    executor: &PullExecutor,
    now: chrono::DateTime<chrono::Utc>,
    stopped_builder_feed: bool,
) -> Result<SelectionPopulation<'a>, JobsError> {
    let id = station.id.as_deref().ok_or_else(|| {
        JobsError::SelectionConflict("tree selection requires a declared station id".into())
    })?;
    // Membership only, so no automation rows (backlog 096a4354).
    let inside = crate::station_tree::subtree(&inputs.stations, &[], id)
        .map_err(JobsError::SelectionConflict)?
        .into_iter()
        .flat_map(|node| node.station.id.into_iter().chain([node.station.name]))
        .collect();
    let placing = crate::station_tree::ClaimPlacing::over(&inputs.stations);
    let mut candidates = Vec::new();
    let mut unavailable_pins = UnavailablePins::default();
    let mut seen = std::collections::BTreeSet::new();
    let carried = carried_builds(packets, scope);
    for (job, steps) in whole(packets) {
        if !seen.insert(job.id.to_string()) {
            return Err(JobsError::SelectionConflict(
                "duplicate selection packet".into(),
            ));
        }
        if job.status != JobStatus::Open
            || !scope.admits(job)
            || recovery_waits(job, steps, now)
            || waits(job)
            || rides_a_train(job)
        {
            continue;
        }
        // Declined by this pull's caller (backlog 96d3dd84): it competes
        // for nothing, so the next eligible packet heads the pull.
        if inputs.declined.contains(job.id.inner().as_uuid()) {
            continue;
        }
        let Some(protocol) = inputs
            .protocols
            .iter()
            .find(|row| row.kind == job.kind && row.version == job.workflow_version)
        else {
            // A newly admitted or repinned packet can arrive in the writer's
            // population without a prepared definition to compare under its
            // fence. A packet needs its exact pinned definition to compete.
            unavailable_pins.record(job);
            continue;
        };
        let mut resolved = crate::agent_spec::resolved_steps(steps, active.get(&job.kind));
        resolved.sort_by_key(|step| (step.sort_order, step.id.to_string()));
        let mut step_ids = std::collections::BTreeSet::new();
        for step in &resolved {
            if !step_ids.insert(step.id.to_string()) {
                return Err(JobsError::SelectionConflict(
                    "duplicate selection step".into(),
                ));
            }
        }
        if let Some(selected) = resolved.iter().find(|step| {
            step.status == StepStatus::Ready
                && !crate::flow_resources::holds_its_place(&step.metadata)
                && !carried_build_waits(&carried, job, step)
                && !pull_refused(step, now)
                && executor.takes(job, step, Some(protocol))
                && (station.predicate.matches(job, std::slice::from_ref(*step))
                    || crate::station_queue::addressed_here(
                        &inside,
                        protocol,
                        std::slice::from_ref(*step),
                    )
                    || placing
                        .resolve(Some(protocol), job, step)
                        .is_some_and(|resolution| {
                            resolution
                                .station
                                .id
                                .as_ref()
                                .is_some_and(|id| inside.contains(id))
                        }))
        }) {
            let raw = steps
                .iter()
                .find(|step| step.id == selected.id)
                .ok_or_else(|| {
                    JobsError::SelectionConflict("selected step identity disappeared".into())
                })?;
            candidates.push((job.clone(), raw.clone()));
        }
    }
    let lent = lent_over(packets);
    let (candidates, withheld) = urgent_first(
        packets,
        scope,
        active,
        inputs,
        executor,
        now,
        candidates,
        &lent,
        stopped_builder_feed,
    )?;
    Ok(SelectionPopulation {
        eligible: in_queue_order(station, candidates, &lent),
        unavailable_pins,
        withheld,
    })
}

/// URGENT FIRST, BEFORE THE CLAIM (design 9115467d Q1, backlog 68d70af5).
/// A registered robot with startable urgent work is offered none of
/// `candidates` below the urgent band: `boss dispatch`'s door would refuse
/// each after the claim, and the claim, the release and the next pull's
/// identical offer were the loop measured on 2026-12-10/11. What was
/// dropped, and the urgent step that did it, is returned beside the rest
/// and never swallowed (review 4467fdcf): a station left with nothing
/// refuses naming it ([`crate::urgent_first::WithheldPull`]), which an
/// unnamed pull takes as ask-the-next-station — the company root last,
/// where the urgent step heads its queue — and a receipt records it.
/// Prepare and the adapters' revalidation both pass through here,
/// so they ask one question. A person's pull is untouched: the door is
/// `boss dispatch`'s, and only a robot's pull runs it.
///
/// The door stays, as the backstop for what the selector cannot read:
/// urgent work outside the policy scope, the exits' rule row, a review
/// its reviewer already decided, the held-pile bound, a landed car.
#[allow(clippy::too_many_arguments)]
fn urgent_first<P: Borrow<Packet>>(
    packets: &[P],
    scope: &JobScope,
    active: &BTreeMap<String, WorkflowSpec>,
    inputs: &TreePullInputs,
    executor: &PullExecutor,
    now: chrono::DateTime<chrono::Utc>,
    candidates: Vec<(Job, Step)>,
    lent: &LentRanks,
    stopped_builder_feed: bool,
) -> Result<(Vec<(Job, Step)>, Option<crate::urgent_first::Withheld>), JobsError> {
    if executor.model.is_none() {
        return Ok((candidates, None));
    }
    let by_id: BTreeMap<String, &Job> = whole(packets)
        .map(|(job, _)| (job.id.to_string(), job))
        .collect();
    let guarded = |job: &Job| {
        crate::urgent_first::guarded(lent.rank(job)).map_err(JobsError::SelectionConflict)
    };
    let mut ranked = Vec::with_capacity(candidates.len());
    for (job, step) in candidates {
        let urgent = guarded(&job)?;
        ranked.push((urgent, (job, step)));
    }
    let standard = ranked.iter().filter(|(urgent, _)| !urgent).count();
    // Only a pull that would offer standard work pays for the walk.
    let held = match standard {
        0 => None,
        _ => urgent_work_held(
            packets, scope, active, inputs, executor, now, &by_id, lent, false,
        )?,
    };
    let Some((job_id, step)) = held else {
        return Ok((
            ranked.into_iter().map(|(_, candidate)| candidate).collect(),
            None,
        ));
    };
    // Only downstream candidates may pass a stopped build. Another
    // platform builder must still wait behind it if room opens.
    let (downstream_may_pass, (job_id, step)) = if stopped_builder_feed {
        match urgent_work_held(
            packets, scope, active, inputs, executor, now, &by_id, lent, true,
        )? {
            Some(startable) => (false, startable),
            None => (true, (job_id, step)),
        }
    } else {
        (false, (job_id, step))
    };
    let mut withheld = 0;
    let eligible = ranked
        .into_iter()
        .filter_map(|(urgent, (job, step))| {
            let downstream = || {
                let resolved = crate::agent_spec::resolved(&step, active.get(&job.kind));
                crate::agent_spec::projected(&resolved.metadata)
                    .is_some_and(|spec| spec.profile != crate::station_feed::FEEDING_PROFILE)
            };
            if urgent || (downstream_may_pass && downstream()) {
                Some((job, step))
            } else {
                withheld += 1;
                None
            }
        })
        .collect();
    Ok((
        eligible,
        (withheld > 0).then(|| crate::urgent_first::Withheld {
            withheld,
            job_id,
            step_id: step.id,
            step: step.spec_slug.unwrap_or_else(|| step.id.to_string()),
        }),
    ))
}

/// The first READY urgent step in the population the executor can start:
/// one named to it, or one waiting unnamed at a station it can serve
/// (backlog efe5454e). Both use the same policy scope, pinned executor and
/// independence checks as selection ([`PullExecutor::takes`]).
/// The door's own exclusions the population can answer are applied here
/// too, so the two cannot disagree on them: a packet that waits, one in a
/// recovery window, one this pull declined, an item an open car already
/// carries, a car whose item waits, a step holding its place.
///
/// For a step already named to this robot, no station need resolve it
/// (review 4467fdcf F2). Direct dispatch can start it even if its `at`
/// names no row. Unnamed work needs a verified route through the tree:
/// `boss dispatch --next` can pull it through the company root.
///
/// A downstream pull may pass over a platform builder when the native
/// feed read proves full with its urgent pass held (backlog 2aa092a6).
/// A free pass, an unread feed, and a tenant run keep the urgent work in
/// the guard. Repair provenance does not fit this native slice.
///
/// FAIL CLOSED. An unreadable band refuses the selection. A step already
/// named to the robot still counts when its exact pinned protocol is
/// unavailable. A step carrying an exit mark is the door's to judge
/// ([`crate::urgent_first::defers_to_the_door`]): it neither counts here
/// nor is passed over there.
#[allow(clippy::too_many_arguments)]
fn urgent_work_held<P: Borrow<Packet>>(
    packets: &[P],
    scope: &JobScope,
    active: &BTreeMap<String, WorkflowSpec>,
    inputs: &TreePullInputs,
    executor: &PullExecutor,
    now: chrono::DateTime<chrono::Utc>,
    by_id: &BTreeMap<String, &Job>,
    lent: &LentRanks,
    pass_feed_stopped_builds: bool,
) -> Result<Option<(boss_core::job::JobId, Step)>, JobsError> {
    let served = unnamed_urgent_stations(&inputs.stations, executor);
    walk_urgent_work(
        packets,
        scope,
        active,
        inputs,
        executor,
        now,
        by_id,
        lent,
        pass_feed_stopped_builds,
        true,
        &served,
        |_, _| true,
        |job, step| Ok(Some((job.id, step))),
    )
}

/// Walk the same eligibility predicates for the native guard and the
/// named dispatch's read-only station candidate projection.
#[allow(clippy::too_many_arguments)]
fn walk_urgent_work<P: Borrow<Packet>, T>(
    packets: &[P],
    scope: &JobScope,
    active: &BTreeMap<String, WorkflowSpec>,
    inputs: &TreePullInputs,
    executor: &PullExecutor,
    now: chrono::DateTime<chrono::Utc>,
    by_id: &BTreeMap<String, &Job>,
    lent: &LentRanks,
    pass_feed_stopped_builds: bool,
    defer_to_cli: bool,
    served: &BTreeSet<String>,
    may_take: impl Fn(&Job, &Step) -> bool,
    mut visit: impl FnMut(&Job, Step) -> Result<Option<T>, JobsError>,
) -> Result<Option<T>, JobsError> {
    let placing = crate::station_tree::ClaimPlacing::over(&inputs.stations);
    let carried = carried_builds(packets, scope);
    for (job, steps) in whole(packets) {
        let item = crate::lent_rank::car_item(job).and_then(|id| by_id.get(id));
        if job.status != JobStatus::Open
            || !scope.admits(job)
            || recovery_waits(job, steps, now)
            || waits(job)
            || rides_a_train(job)
            || inputs.declined.contains(job.id.inner().as_uuid())
            || item.is_some_and(|item| crate::block::waits_on(&item.metadata).is_some())
        {
            continue;
        }
        let protocol = inputs
            .protocols
            .iter()
            .find(|row| row.kind == job.kind && row.version == job.workflow_version);
        for step in crate::agent_spec::resolved_steps(steps, active.get(&job.kind)) {
            if step.status != StepStatus::Ready
                || step
                    .assignee_id
                    .as_deref()
                    .is_some_and(|holder| !executor.is(holder))
                || crate::flow_resources::holds_its_place(&step.metadata)
                || pull_refused(&step, now)
                || carried_build_waits(&carried, job, &step)
                || !may_take(job, &step)
                || (defer_to_cli && crate::urgent_first::defers_to_the_door(&step.metadata))
                || !crate::urgent_first::guarded(lent.rank(job))
                    .map_err(JobsError::SelectionConflict)?
            {
                continue;
            }
            // A reader cannot place an otherwise eligible projected step
            // at a station without its exact protocol pin. One this caller
            // could never take is not their urgent work wherever it stands,
            // and refuses nothing (backlog 21258ad8).
            if !defer_to_cli
                && !served.is_empty()
                && protocol.is_none()
                && step.metadata.get(crate::credential_executor::KEY).is_none()
                && executor.takes(job, &step, None)
            {
                return Err(JobsError::SelectionConflict(format!(
                    "urgent packet {} has no readable pinned protocol",
                    job.id,
                )));
            }
            if pass_feed_stopped_builds
                && protocol.is_some()
                && crate::agent_spec::declared_tenant_repo(&job.metadata).is_none()
                && crate::agent_spec::projected(&step.metadata)
                    .is_some_and(|spec| spec.profile == crate::station_feed::FEEDING_PROFILE)
            {
                continue;
            }
            let reachable = step.assignee_id.is_some()
                || protocol.is_some_and(|protocol| {
                    !served.is_empty()
                        && step.metadata.get(crate::credential_executor::KEY).is_none()
                        && placing
                            .resolve(Some(protocol), job, &step)
                            .and_then(|resolution| resolution.station.id.as_ref())
                            .is_some_and(|id| served.contains(id))
                });
            if reachable
                && protocol.is_none_or(|protocol| executor.takes(job, &step, Some(protocol)))
                && let Some(result) = visit(job, step)?
            {
                return Ok(Some(result));
            }
        }
    }
    Ok(None)
}

/// The unnamed pull asks the company root after the executor's seats.
/// Count only work attached to that tree, where the root and the work's
/// station both admit the executor's recorded role and model.
fn unnamed_urgent_stations(stations: &[StationSpec], executor: &PullExecutor) -> BTreeSet<String> {
    let Some(root) = urgent_station_root(stations) else {
        return BTreeSet::new();
    };
    serves_urgent_tree(stations, executor, &root.name).unwrap_or_default()
}

fn urgent_station_root(stations: &[StationSpec]) -> Option<&StationSpec> {
    let mut roots = crate::station_tree::tree_rows(stations)
        .into_iter()
        .filter(|row| {
            row.parent.is_none() && !crate::station_projection::in_derived_namespace(&row.name)
        });
    let (Some(root), None) = (roots.next(), roots.next()) else {
        return None;
    };
    Some(root)
}

fn serves_urgent_tree(
    stations: &[StationSpec],
    executor: &PullExecutor,
    start: &str,
) -> Result<BTreeSet<String>, JobsError> {
    let roles: Vec<&str> = executor.roles.iter().map(String::as_str).collect();
    let serves = |station: &StationSpec| {
        station.capability.as_ref().is_none_or(|capability| {
            capability.admits_roles(&roles) && capability.allows_model(executor.model.as_slice())
        })
    };
    let start_row = stations
        .iter()
        .find(|row| row.name == start && row.id.is_some())
        .ok_or_else(|| {
            JobsError::SelectionConflict(format!("served station {start} is not in the tree"))
        })?;
    if !serves(start_row) {
        return Ok(BTreeSet::new());
    }
    let nodes =
        crate::station_tree::subtree(stations, &[], start).map_err(JobsError::SelectionConflict)?;
    Ok(nodes
        .into_iter()
        .filter(|node| serves(&node.station))
        .filter_map(|node| node.station.id)
        .collect())
}

/// Return the complete bounded set from the stations the actor actually
/// pulls. The named door rechecks standing and can still pass a candidate
/// whose packet, source car or run moved after this read.
#[allow(clippy::too_many_arguments)]
pub(crate) fn unnamed_urgent_candidates(
    packets: &[Packet],
    scope: &JobScope,
    active: &BTreeMap<String, WorkflowSpec>,
    inputs: &TreePullInputs,
    executor: &PullExecutor,
    seats: &[String],
    now: chrono::DateTime<chrono::Utc>,
    claimable: impl Fn(&Job, &Step) -> bool,
) -> Result<Vec<Value>, JobsError> {
    let root = urgent_station_root(&inputs.stations).ok_or_else(|| {
        JobsError::SelectionConflict("the station tree has no unique root".into())
    })?;
    let mut served = BTreeSet::new();
    for name in seats
        .iter()
        .map(String::as_str)
        .chain(std::iter::once(root.name.as_str()))
    {
        served.extend(serves_urgent_tree(&inputs.stations, executor, name)?);
    }
    let by_id = packets
        .iter()
        .map(|(job, _)| (job.id.to_string(), job))
        .collect();
    let lent = lent_over(packets);
    let mut rows = Vec::new();
    walk_urgent_work(
        packets,
        scope,
        active,
        inputs,
        executor,
        now,
        &by_id,
        &lent,
        false,
        // Named dispatch is the door that reads the live exit rules.
        false,
        &served,
        |job, step| {
            step.assignee_id.is_none()
                && step
                    .spec_slug
                    .as_deref()
                    .is_some_and(|slug| !slug.is_empty())
                && claimable(job, step)
        },
        |job, step| {
            if rows.len() == crate::urgent_first::STATION_CANDIDATES_LIMIT {
                return Err(JobsError::SelectionConflict(
                    "the urgent station candidates exceed the bounded read".into(),
                ));
            }
            rows.push(serde_json::json!({
                "job_id": job.id, "job_title": job.title, "workflow": job.kind,
                "opened_on": job.opened_on, "priority": lent.rank(job),
                "step": { "id": step.id, "spec_slug": step.spec_slug,
                          "status": step.status, "assignee_id": step.assignee_id },
            }));
            Ok(None::<()>)
        },
    )?;
    Ok(rows)
}

/// Both native pulls judge the packet's sequencing wait and deferral.
/// A car review reads its source item's sequencing edge only.
fn waits(job: &Job) -> bool {
    !matches!(crate::block::withheld(job), crate::block::Withheld::Open)
}

/// Is `job` a car an open train carries (backlog 5ea4b485)? Boarding
/// leaves its review step ready, so the car would compete for a review
/// seat's pull the whole flight, and `boss dispatch --step review` then
/// refuses it as already collected — measured on car 5c8007d3 aboard
/// train 8703d1b9, 2026-12-14. Neither pull takes it, held or not, and
/// whoever pulls (a robot already passed the unheld one over); it stays
/// a member of its station, and a car the train leaves behind loses the
/// stamp and competes again. One predicate with the queue read:
/// [`crate::car::aboard`].
fn rides_a_train(job: &Job) -> bool {
    crate::car::aboard(&job.kind, &job.metadata).is_some()
}

/// The candidates ordered by the station's discipline — the one ordering
/// the queue reader uses, so the head is always the first of them.
fn in_queue_order(
    station: &StationSpec,
    candidates: Vec<(Job, Step)>,
    lent: &LentRanks,
) -> Vec<(Job, Step)> {
    let mut ordered: Vec<_> = candidates.iter().map(|(job, _)| job.clone()).collect();
    // The step each would claim is the one the queue reader judges owed
    // work by — a returned repair (backlog 205ce78a) or a review owed on a
    // car (backlog 544984e5).
    let owed: BTreeMap<String, crate::station_queue::Owed> = candidates
        .iter()
        .filter_map(|(job, step)| {
            crate::station_queue::owed(job, step).map(|o| (job.id.to_string(), o))
        })
        .collect();
    crate::station_queue::order_owed_first(&station.discipline, &mut ordered, &owed, lent);
    let mut by_id: BTreeMap<String, (Job, Step)> = candidates
        .into_iter()
        .map(|candidate| (candidate.0.id.to_string(), candidate))
        .collect();
    ordered
        .into_iter()
        .filter_map(|job| by_id.remove(&job.id.to_string()))
        .collect()
}

/// Whether a pull's own dispatch door refused `step` inside the pass-over
/// window (backlog 68d70af5). The doors judged after a native claim read
/// what selection cannot — the edit level, a review verdict, a car that
/// carries the packet — so each refusal handed the claim back and the
/// next pull claimed the same head again: a claim, a refusal and a
/// release per pull, and a seat that pulled nothing. Only a verdict on
/// the step or its packet marks it; one on the caller (urgent-first) or
/// a failed read does not (review 487bd417 B1); the selector judges the
/// caller's urgent work itself, before any claim ([`urgent_first`],
/// design 9115467d). Nothing is written and
/// no queue row is hidden; the step's `released` record says why, and it
/// competes again once nominated, once claimed, or once the window ends
/// ([`crate::step_release::passed_over_until`]). The tree pull passes
/// over the STEP and lets the packet's next ready step here compete; the
/// flat pull passes over the PACKET whose head it is, as both treat
/// `holds_its_place` — so a packet-level door may cost a tree pull one
/// hand-back per ready step of that packet (review 487bd417 N1).
fn pull_refused(step: &Step, now: chrono::DateTime<chrono::Utc>) -> bool {
    crate::step_release::passed_over_until(step.assignee_id.as_deref(), &step.metadata, now)
        .is_some()
}

/// Complete, policy-scoped station membership, ordered by the same function
/// as the queue reader. An ACTIVE step is never a fresh acquisition.
pub fn head<P: Borrow<Packet>>(
    station: &StationSpec,
    scope: &JobScope,
    active: &BTreeMap<String, WorkflowSpec>,
    packets: &[P],
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<(Job, Step)>, JobsError> {
    competitors(station, scope, active, packets, now)
        .map(|competitors| competitors.into_iter().next())
}

/// AN ORDINARY PULL IS AN ORDINARY CLAIM (design 11c82c25, approved by
/// emp-david on e729dff8 2026-11-24; backlog 85940e9c). A packet whose
/// recorded recovery window is still waiting, or cannot be established,
/// does not compete for a station's head: a pull that took its READY
/// triage made it ACTIVE, the machine read that as work taking the item
/// and ended the hold, and a triage could then close it inside its
/// window. The judgment is the canonical claim reader's at the instant
/// the caller names, so the door's prepare and the adapters'
/// revalidation ask one question. Nothing is written and no queue row is
/// hidden: the packet competes again once its window elapses or the
/// machine ends the hold.
///
/// A ROUTE TO REAL WORK IS NOT WAITING (review 42570324 B1, 2026-11-26).
/// The completion fence admits a person routing the packet to real work
/// inside the window — choosing work is not deciding the window elapsed
/// (`recovery_hold::real_work_disposition`) — so once a step of the
/// packet is completed with such a route, the step it opened is work to
/// hand out. Passed over, it sat unpulled for up to seven days and the
/// machine's retraction then withdrew it as `stale` at the deadline. The
/// pass-over guards only the packet no person has routed yet.
fn recovery_waits(job: &Job, steps: &[Step], now: chrono::DateTime<chrono::Utc>) -> bool {
    let routed = steps.iter().any(|step| {
        step.status == StepStatus::Completed
            && crate::recovery_hold::real_work_disposition(step.metadata.get("disposition"))
    });
    !routed
        && crate::recovery_hold::admit_claim(
            &job.metadata,
            now,
            crate::recovery_hold::ClaimIntent::Ordinary,
        )
        .is_err()
}

/// Every packet that competed for the head of a station pull, in queue
/// order, each with the step it would have claimed.
fn competitors<P: Borrow<Packet>>(
    station: &StationSpec,
    scope: &JobScope,
    active: &BTreeMap<String, WorkflowSpec>,
    packets: &[P],
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Vec<(Job, Step)>, JobsError> {
    let clause = station.predicate.step.as_ref();
    if clause.is_none() && station.id.is_none() {
        return Err(JobsError::SelectionConflict(
            "station declares neither a tree identity nor a step to claim".into(),
        ));
    }
    if station.version <= 0 || station.terminal_window_days.is_some() {
        return Err(JobsError::SelectionConflict(
            "selection requires an exact in-flight station version".into(),
        ));
    }
    let mut candidates = Vec::new();
    let mut ids = std::collections::BTreeSet::new();
    let carried = carried_builds(packets, scope);
    for (job, steps) in whole(packets) {
        if !ids.insert(job.id.to_string()) {
            return Err(JobsError::SelectionConflict(
                "duplicate selection packet".into(),
            ));
        }
        if job.status != JobStatus::Open
            || !scope.admits(job)
            || recovery_waits(job, steps, now)
            || waits(job)
            || rides_a_train(job)
        {
            continue;
        }
        let resolved = crate::agent_spec::resolved_steps(steps, active.get(&job.kind));
        if clause.is_some() && !station.predicate.matches(job, &resolved) {
            continue;
        }
        let mut matching: Vec<_> = resolved
            .iter()
            .filter(|step| {
                step.status == StepStatus::Ready
                    && !carried_build_waits(&carried, job, step)
                    && match clause {
                        Some(clause) => clause.matches(step),
                        None => step
                            .metadata
                            .get(crate::station_tree::AT_KEY)
                            .and_then(Value::as_str)
                            .is_some_and(|address| station.id.as_deref() == Some(address)),
                    }
            })
            .collect();
        if matching.is_empty() {
            continue;
        }
        if clause.is_some() && matching.len() != 1 {
            return Err(JobsError::SelectionConflict(
                "station packet has an ambiguous claim step".into(),
            ));
        }
        matching.sort_by_key(|step| (step.sort_order, step.id.to_string()));
        // A step HOLDING ITS PLACE in an exhausted pool's line is not
        // offered again: claim-next took only the head, so the next caller
        // met the same refused step and was refused again (backlog
        // 587f395a, measured on 3a7be357). It stays queued at this
        // station, and heads it again once a release re-offers it
        // (`jobs.reoffer_waiting`).
        if crate::flow_resources::holds_its_place(&matching[0].metadata)
            || pull_refused(matching[0], now)
        {
            continue;
        }
        let raw: Vec<_> = steps
            .iter()
            .filter(|step| step.id == matching[0].id)
            .collect();
        if raw.len() != 1 {
            return Err(JobsError::SelectionConflict(
                "selected step identity is not unique in its packet".into(),
            ));
        }
        candidates.push((job.clone(), raw[0].clone()));
    }
    Ok(in_queue_order(station, candidates, &lent_over(packets)))
}

/// Derived stations receive a reader timestamp on every resolution. Compare
/// their operational definition rather than mistaking that timestamp for a
/// changed predicate. The observed timestamp remains in the receipt.
pub fn same_definition(left: &StationSpec, right: &StationSpec) -> bool {
    let mut normalized = right.clone();
    normalized.created_at = left.created_at;
    left == &normalized
}

/// What a receipt's `competitor_digest` records, carried in every receipt
/// beside it as `of`.
///
/// VERSIONED, because a receipt keeps the definition it was written
/// under, and the replay check (`require_read_scope`) reads only `count`
/// and `admitted_by`, so every stored shape still replays. Receipts from
/// a8e91ac5 until a710eec5 carry an unversioned text and a sha256 over
/// each competitor's content; receipts from a710eec5 until 16a9f940
/// carry "v2: …" and a sha256 over each competitor's stored row version
/// (PostgreSQL `xmin`). Neither sha256 was read by anything, and the v2
/// one could be recomputed by nobody: an `xmin` is in no event and moves
/// under a truncate-and-reinsert restore, so the same operations on two
/// clusters gave two digests. A field claiming recomputability it does
/// not have is a worse record than none, so new receipts carry no sha256
/// (backlog 16a9f940).
pub const COMPETITOR_DIGEST_OF: &str = "v3: count is how many packets competed for the head, head included; admitted_by is the read scope every one of them passed when it was read. No digest of their ids, revisions or order is kept: no stored revision can be recomputed from the log";

impl SelectionContext {
    /// The id of the tree station this selection's claim stands at, where
    /// its resources are judged (backlog 30c1efe8): the receipt's
    /// `claim_station` on a tree selection, else the station pulled from
    /// when it stands in the tree. None is no station: the claim door
    /// refuses a billed claim with none (review 87c07f9c B1) rather than
    /// let the adapters judge it at the root. The selection door builds a
    /// tree selection for every station row with an id
    /// (`http::stations`), so the `station.id` arm is reached only by a
    /// context built without the door.
    pub(crate) fn claim_station_id(&self) -> Option<String> {
        let Some(tree) = &self.tree_selection else {
            return self.station.id.clone();
        };
        let protocol = tree.inputs.protocols.iter().find(|row| {
            row.kind == self.validated_job.kind
                && row.version == self.validated_job.workflow_version
        });
        let resolved = crate::agent_spec::resolved(
            &self.validated_step,
            self.active_workflows.get(&self.validated_job.kind),
        );
        crate::station_tree::resolve_claim_station(
            &tree.inputs.stations,
            protocol,
            &self.validated_job,
            &resolved,
        )
        .and_then(|resolution| resolution.station.id.clone())
    }

    /// `now` is the claim's own instant, its stamp: the head is judged
    /// under the adapter's lock at the time the claim records (design
    /// 11c82c25), not at the door's earlier prepare.
    pub fn revalidate<P: Borrow<Packet>>(
        &self,
        packets: &[P],
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), JobsError> {
        self.revalidated_competitors(packets, now, false)
            .map(|_| ())
    }

    /// Revalidate the head over the population the transaction read, and
    /// return the evidence a receipt keeps of it, as the keys to merge
    /// into its owner consumption: the head packet whole
    /// (`competing_head`), the count of every packet that COMPETED for
    /// it with the scope each one passed (`competitor_digest`), and the
    /// population counts and bounded unavailable pin names
    /// (`population_read`).
    ///
    /// The receipt copied every scope-visible open packet until 2026-11-18,
    /// competitor or not, and spent the whole five-second ingress budget
    /// serializing that copy at production's 1,501 open packets (backlog
    /// f999363f). It then copied every competitor whole, which failed the
    /// same way once 1,000+ READY steps competed: 1,101 competitors were
    /// refused in 5.051 s "during evidence serialization" (backlog
    /// a8e91ac5). The receipt now grows with neither: the head is whole,
    /// the rest are counted, and the scope every competitor passed is
    /// recorded beside the count so a replay's read-scope check stays
    /// sound without their bindings. No sha256 of the rest since
    /// 16a9f940: nothing read it and nobody could recompute it.
    pub fn revalidated_evidence<P: Borrow<Packet>>(
        &self,
        packets: &[P],
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<serde_json::Map<String, Value>, JobsError> {
        self.revalidated_evidence_at_feed(packets, now, None)
    }

    pub(crate) fn revalidated_evidence_at_feed<P: Borrow<Packet>>(
        &self,
        packets: &[P],
        now: chrono::DateTime<chrono::Utc>,
        feed_stop: Option<&crate::station_feed::ConfirmedPullStop>,
    ) -> Result<serde_json::Map<String, Value>, JobsError> {
        let population = self.revalidated_competitors(packets, now, feed_stop.is_some())?;
        let competing = population.eligible.len();
        let head = whole(packets)
            .find(|(job, _)| job.id == self.validated_job.id)
            .ok_or_else(|| {
                JobsError::SelectionConflict("selected packet left the population read".into())
            })?;
        let mut evidence = serde_json::json!({
            "competing_head": head,
            "competitor_digest": {
                "count": competing,
                "admitted_by": self.scope,
                "of": COMPETITOR_DIGEST_OF,
            },
            "population_read": {"open_packets": packets.len(), "competing": competing},
        });
        let skipped = &population.unavailable_pins;
        if skipped.count > 0 {
            evidence["population_read"]["skipped_unavailable_pin"] = skipped.count.into();
            evidence["population_read"]["unavailable_pins"] = serde_json::json!(skipped.names());
            evidence["population_read"]["unavailable_pin_names_omitted"] =
                skipped.names_omitted.into();
        }
        // The offer says when it is ranked for another packet's need
        // (backlog 95c4b516).
        if let Some(loan) = lent_over(packets).of(&head.0.id.to_string()) {
            evidence["population_read"]["lent_rank"] = serde_json::json!(loan);
        }
        // The head may stand here only because standard work ahead of it
        // was withheld (review 4467fdcf F3): the count and the one urgent
        // step that did it, never the steps withheld.
        if let Some(withheld) = &population.withheld {
            evidence["population_read"]["withheld_for_urgent"] = serde_json::json!(withheld);
        }
        if let Some(feed_stop) = feed_stop {
            evidence["population_read"]["urgent_builder_feed"] = serde_json::json!(feed_stop);
        }
        match evidence {
            Value::Object(keys) => Ok(keys),
            _ => Err(JobsError::Storage(
                "selection evidence is not an object".into(),
            )),
        }
    }

    /// Every packet that competed for the head, in queue order, refused
    /// unless the validated claim still heads it.
    fn revalidated_competitors<'a, P: Borrow<Packet>>(
        &self,
        packets: &'a [P],
        now: chrono::DateTime<chrono::Utc>,
        stopped_builder_feed: bool,
    ) -> Result<SelectionPopulation<'a>, JobsError> {
        let population = match &self.tree_selection {
            Some(tree) => competitors_in_tree(
                &self.station,
                &self.scope,
                &self.active_workflows,
                packets,
                &tree.inputs,
                &tree.executor,
                now,
                stopped_builder_feed,
            )?,
            None => SelectionPopulation {
                eligible: competitors(
                    &self.station,
                    &self.scope,
                    &self.active_workflows,
                    packets,
                    now,
                )?,
                unavailable_pins: UnavailablePins::default(),
                withheld: None,
            },
        };
        if population.eligible.first()
            != Some(&(self.validated_job.clone(), self.validated_step.clone()))
        {
            return Err(JobsError::SelectionConflict(HEAD_MOVED.into()));
        }
        Ok(population)
    }

    pub fn record_consumed(
        &self,
        actor: &str,
        stamp: &boss_core::publisher::EventStamp,
        claimed: &Step,
        consumption: Value,
    ) -> Result<(SelectionReceipt, Vec<boss_core::event::Event>), JobsError> {
        self.record_attempt_consumed(actor, stamp, claimed, consumption, None)
    }

    pub(crate) fn record_attempt_consumed(
        &self,
        actor: &str,
        stamp: &boss_core::publisher::EventStamp,
        step: &Step,
        consumption: Value,
        refusal: Option<&crate::flow_resources::Refusal>,
    ) -> Result<(SelectionReceipt, Vec<boss_core::event::Event>), JobsError> {
        let deadline = self
            .native_authority
            .as_ref()
            .map(|observation| observation.ingress.deadline());
        let (original, mut event) = self.record(actor, stamp, step)?;
        let mut value = original.value().clone();
        if let Some(refusal) = refusal {
            event.kind = crate::events::STATION_RESOURCE_REFUSED.into();
            let object = value
                .as_object_mut()
                .ok_or_else(|| JobsError::Storage("selection receipt is not an object".into()))?;
            object.remove("claimed_step");
            object.insert("refused_step".into(), serde_json::json!(step));
            object.insert("outcome".into(), serde_json::json!("resource-refused"));
            object.insert("refusal".into(), serde_json::json!(refusal));
        }
        value["owner_consumption_hash"] = serde_json::json!(
            crate::selection_serialization::canonical_hash(&consumption, deadline)?
        );
        value["owner_consumption"] = consumption;
        let receipt = SelectionReceipt::from_value_before(value, deadline)?;
        if self.native_authority.is_some() {
            receipt.require_read_scope(&self.scope)?;
        }
        event.payload["receipt_json"] = serde_json::json!(receipt.json());
        let events = crate::selection_evidence::conserve_before(&receipt, event, stamp, deadline)?;
        Ok((receipt, events))
    }

    pub fn record(
        &self,
        actor: &str,
        stamp: &boss_core::publisher::EventStamp,
        claimed: &Step,
    ) -> Result<(SelectionReceipt, boss_core::event::Event), JobsError> {
        let mut event = stamp.event(crate::events::STATION_CLAIMED, serde_json::json!({}));
        use sha2::Digest;
        let station = serde_json::json!(self.station);
        let station_hash = hex::encode(sha2::Sha256::digest(boss_core::job::canonical_json_bytes(
            &station,
        )));
        let mut receipt = serde_json::json!({
            "version":2,
            "event_id":event.id,
            "event_actor":event.payload.get("_actor"),
            "request_id":self.request_id,
            "actor":actor,
            "station":station,
            "station_hash":station_hash,
            "selected":{"job_id":self.validated_job.id,"workflow_kind":self.validated_job.kind,
                "workflow_version":self.validated_job.workflow_version,"step_id":claimed.id},
            "validated":{"job":self.validated_job,"step":self.validated_step,
                "workflows":self.active_workflows,"scope":self.scope,
                "actor_observation":self.actor_observation.as_ref().map(|observation| serde_json::json!({
                    "holder":observation.holder,"row":observation.row,
                    "requested_user":observation.requested_user,
                    "method":"actual agent and alias owner writer lock",
                }))},
            "claimed_step":claimed,
            "selected_at":stamp.timestamp,
        });
        if let Some(tree) = &self.tree_selection {
            let protocol = tree.inputs.protocols.iter().find(|row| {
                row.kind == self.validated_job.kind
                    && row.version == self.validated_job.workflow_version
            });
            let resolved = crate::agent_spec::resolved(
                &self.validated_step,
                self.active_workflows.get(&self.validated_job.kind),
            );
            let resolution = crate::station_tree::resolve_claim_station(
                &tree.inputs.stations,
                protocol,
                &self.validated_job,
                &resolved,
            )
            .ok_or_else(|| {
                JobsError::SelectionConflict(
                    "selected tree step has no resolvable claim station".into(),
                )
            })?;
            receipt["claim_station"] = serde_json::json!({
                "id":resolution.station.id,
                "name":resolution.station.name,
            });
            receipt["station_resolution"] = serde_json::json!(resolution.method);
            if let Some(reason) = resolution.reason {
                receipt["station_resolution_reason"] = serde_json::json!(reason);
            }
            // What the caller narrowed this pull by is on its record
            // (backlog 96d3dd84); absent when it declined nothing, as
            // every receipt before it.
            if !tree.inputs.declined.is_empty() {
                receipt["declined"] = serde_json::json!(tree.inputs.declined);
            }
        }
        let deadline = self
            .native_authority
            .as_ref()
            .map(|observation| observation.ingress.deadline());
        let receipt = SelectionReceipt::from_value_before(receipt, deadline)?;
        event.payload["receipt_json"] = serde_json::json!(receipt.json());
        Ok((receipt, event))
    }
}

pub fn replay(
    receipt: &Value,
    actor: &str,
    station: &str,
    request_id: uuid::Uuid,
) -> Result<(), JobsError> {
    if receipt.get("actor").and_then(Value::as_str) != Some(actor)
        || receipt.pointer("/station/name").and_then(Value::as_str) != Some(station)
        || receipt.get("request_id").and_then(Value::as_str)
            != Some(request_id.to_string().as_str())
    {
        return Err(JobsError::SelectionConflict(
            "selection request identity was reused with a different actor or station".into(),
        ));
    }
    Ok(())
}

/// The Empty original of a pull that found `station` with no ready step
/// (design ecc45bb1 Q1, item 2ae53ee2), and the fact that conserves it.
/// The pool runner settles a pull only on its request's own original, so
/// without one an empty build station read as no answer and the runner
/// pulled, and launched, again on every tick.
///
/// `None` when the station serves no `empty_recheck_minutes`: such a
/// station stores nothing and its empty pull answers 204 alone, as every
/// station did before. Storing an Empty with a recheck time nobody
/// declared would put a number of the store's own on the record, which
/// the pool runner would then obey (rule 33fbff95), and it would add a
/// row for every empty pull at stations no runner settles on.
///
/// `check_at` is the stamp's instant plus the station row's interval,
/// and the receipt carries the row it was judged by (`station`,
/// `station_hash`), so the interval it used is on the record beside it.
/// It names no packet, claimed step, refused step or refusal, so
/// [`SelectionReceipt::is_empty_pull`] reads it, and nothing is claimed.
///
/// `declined` is what the caller narrowed this pull by, recorded as a
/// claimed receipt records it (backlog 96d3dd84) and absent when empty. A
/// station whose only ready step was declined reaches here too, and
/// without the list its receipt would say the station had none (review
/// 0f96725c F3).
pub fn empty_pull(
    station: &crate::stations::StationSpec,
    actor: &str,
    request_id: uuid::Uuid,
    declined: &std::collections::BTreeSet<uuid::Uuid>,
    stamp: &boss_core::publisher::EventStamp,
) -> Result<Option<(SelectionReceipt, boss_core::event::Event)>, JobsError> {
    let Some(minutes) = station.empty_recheck_minutes else {
        return Ok(None);
    };
    use sha2::Digest;
    let mut event = stamp.event(crate::events::STATION_PULL_EMPTY, serde_json::json!({}));
    let row = serde_json::json!(station);
    let station_hash = hex::encode(sha2::Sha256::digest(boss_core::job::canonical_json_bytes(
        &row,
    )));
    let check_at = stamp.timestamp + chrono::Duration::minutes(i64::from(minutes));
    let mut receipt = serde_json::json!({
        "version": 2,
        "event_id": event.id,
        "event_actor": event.payload.get("_actor"),
        "request_id": request_id,
        "actor": actor,
        "station": row,
        "station_hash": station_hash,
        "outcome": "empty",
        "judged_at": stamp.timestamp,
        "check_at": check_at,
    });
    if !declined.is_empty() {
        receipt["declined"] = serde_json::json!(declined);
    }
    let receipt = SelectionReceipt::from_value(receipt)?;
    if !receipt.is_empty_pull() {
        return Err(JobsError::Storage(
            "an empty pull's receipt does not read as an Empty original".into(),
        ));
    }
    event.payload["receipt_json"] = serde_json::json!(receipt.json());
    Ok(Some((receipt, event)))
}

#[cfg(test)]
pub(crate) mod tree_pull_tests {
    use super::*;
    use crate::recovery_hold::{HELD_DAYS, HOLD_ENDED, RECOVERED_AT};

    /// The instant a pull is judged at: the deadline of the window below.
    fn at() -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339("2026-11-29T03:30:00.881332489Z")
            .unwrap()
            .into()
    }

    /// The recorded window of the watches measured on 85940e9c.
    fn held(job: &mut Job) {
        job.metadata = serde_json::json!({
            RECOVERED_AT: "2026-11-22T03:30:00.881332489Z",
            HELD_DAYS: 7,
        });
    }

    #[test]
    fn an_ordinary_pull_skips_a_waiting_recovery_window_until_its_exact_deadline() {
        let (station, mut first, first_step) = fixture();
        held(&mut first);
        first.priority = boss_core::job::Priority::Urgent;
        let (_, behind, _) = fixture();
        let mut behind_step = Step::new(behind.id, "task", "Work", 0);
        behind_step.spec_slug = first_step.spec_slug.clone();
        behind_step.status = StepStatus::Ready;
        behind_step.metadata = first_step.metadata.clone();
        let packets = [
            (first.clone(), vec![first_step.clone()]),
            (behind.clone(), vec![behind_step]),
        ];
        let pulled = |now| {
            head(&station, &JobScope::All, &BTreeMap::new(), &packets, now)
                .unwrap()
                .map(|(job, _)| job.id)
        };
        let before = at() - chrono::Duration::nanoseconds(1);
        assert_eq!(
            pulled(before),
            Some(behind.id),
            "the held urgent packet is passed over, the work behind it is not"
        );
        assert_eq!(
            pulled(at()),
            Some(first.id),
            "the window ends at its deadline"
        );
        let alone = [(first.clone(), vec![first_step])];
        assert!(
            head(&station, &JobScope::All, &BTreeMap::new(), &alone, before)
                .unwrap()
                .is_none(),
            "a held packet alone is an empty pull, never a refused one"
        );
    }

    #[test]
    fn an_ordinary_pull_skips_an_unknown_window_and_takes_relapse_and_ended_holds() {
        let (station, mut job, step) = fixture();
        let pulled = |job: &Job| {
            head(
                &station,
                &JobScope::All,
                &BTreeMap::new(),
                &[(job.clone(), vec![step.clone()])],
                at(),
            )
            .unwrap()
            .is_some()
        };
        for unknown in [
            serde_json::json!({HELD_DAYS: 7}),
            serde_json::json!({RECOVERED_AT: "unread", HELD_DAYS: 7}),
            serde_json::json!({RECOVERED_AT: "2026-11-22T00:00:00Z", HELD_DAYS: "7"}),
            serde_json::json!({RECOVERED_AT: "2026-11-22T00:00:00Z", HELD_DAYS: 7, HOLD_ENDED: "x"}),
        ] {
            job.metadata = unknown.clone();
            assert!(!pulled(&job), "unknown timing is not expiry: {unknown}");
        }
        for ordinary in [
            serde_json::json!({}),
            serde_json::json!({RECOVERED_AT: "legacy note"}),
            serde_json::json!({RECOVERED_AT: null, HELD_DAYS: null, HOLD_ENDED: null}),
            serde_json::json!({RECOVERED_AT: "2026-11-28T00:00:00Z", HELD_DAYS: null,
                HOLD_ENDED: "`build` is active"}),
        ] {
            job.metadata = ordinary.clone();
            assert!(pulled(&job), "no recorded window holds it: {ordinary}");
        }
    }

    #[test]
    fn a_tree_pull_skips_a_waiting_recovery_window_and_revalidation_agrees() {
        let (root, mut job, step, inputs, executor) = tree_fixture();
        held(&mut job);
        let packets = [(job.clone(), vec![step.clone()])];
        let before = at() - chrono::Duration::nanoseconds(1);
        let pulled = |now| {
            head_in_tree(
                &root,
                &JobScope::All,
                &BTreeMap::new(),
                &packets,
                &inputs,
                &executor,
                now,
            )
            .unwrap()
        };
        assert!(pulled(before).is_none());
        assert_eq!(pulled(at()).map(|(_, s)| s.id), Some(step.id));
        // A head selected at the deadline is refused if the adapter's own
        // instant reads the window still waiting: one question, two reads.
        let context = SelectionContext {
            native_authority: None,
            actor_observation: None,
            prepared_policy: None,
            definition_fence: None,
            request_id: uuid::Uuid::new_v4(),
            station: root.clone(),
            scope: JobScope::All,
            active_workflows: BTreeMap::new(),
            tree_selection: Some(TreeSelection {
                inputs: inputs.clone(),
                executor: executor.clone(),
            }),
            validated_job: job.clone(),
            validated_step: step.clone(),
        };
        assert!(context.revalidate(&packets, at()).is_ok());
        assert!(matches!(
            context.revalidate(&packets, before),
            Err(JobsError::SelectionConflict(_))
        ));
    }

    /// A triage a person completed on this packet, with `disposition`.
    fn triaged(job: &Job, disposition: Option<&str>) -> Step {
        let mut triage = Step::new(job.id, "task", "Triage", 0);
        triage.spec_slug = Some("triage".into());
        triage.status = StepStatus::Completed;
        if let Some(disposition) = disposition {
            triage.metadata = serde_json::json!({"disposition": disposition});
        }
        triage
    }

    /// WORK A PERSON ROUTED INSIDE THE WINDOW IS PULLED (review 42570324
    /// B1, car b44c0e94). The completion fence admits a real-work route
    /// inside a waiting window ("choosing real work is distinct from
    /// deciding that a window elapsed"), so the step that route opens is
    /// work to hand out. Passed over, it waited out the whole window
    /// unpulled and the machine then withdrew it as `stale` at the
    /// deadline. Every real-work route is pulled; a packet whose triage
    /// has chosen none is still passed over.
    #[test]
    fn an_ordinary_pull_takes_the_step_a_real_work_route_opened_inside_the_window() {
        let (station, mut job, mut routed) = fixture();
        held(&mut job);
        routed.sort_order = 1;
        routed.spec_slug = Some("build".into());
        let before = at() - chrono::Duration::nanoseconds(1);
        let pulled = |triage: Step| {
            head(
                &station,
                &JobScope::All,
                &BTreeMap::new(),
                &[(job.clone(), vec![triage, routed.clone()])],
                before,
            )
            .unwrap()
            .map(|(_, step)| step.id)
        };
        for route in ["build", "verify", "design"] {
            assert_eq!(
                pulled(triaged(&job, Some(route))),
                Some(routed.id),
                "a `{route}` route chosen inside the window is work to hand out"
            );
        }
        assert_eq!(
            pulled(triaged(&job, None)),
            None,
            "a completed triage with no recorded route chose no real work"
        );
        assert_eq!(
            pulled(triaged(&job, Some("stale"))),
            None,
            "a withdrawal is not a real-work route"
        );
        let mut skipped = triaged(&job, Some("build"));
        skipped.status = StepStatus::Skipped;
        assert_eq!(
            pulled(skipped),
            None,
            "a route is chosen by completing a step, not by skipping one"
        );
    }

    #[test]
    fn a_tree_pull_takes_a_routed_step_inside_the_window_and_revalidation_agrees() {
        let (root, mut job, mut routed, inputs, executor) = tree_fixture();
        held(&mut job);
        routed.sort_order = 1;
        let triage = triaged(&job, Some("build"));
        let packets = [(job.clone(), vec![triage, routed.clone()])];
        let before = at() - chrono::Duration::nanoseconds(1);
        let selected = head_in_tree(
            &root,
            &JobScope::All,
            &BTreeMap::new(),
            &packets,
            &inputs,
            &executor,
            before,
        )
        .unwrap();
        assert_eq!(selected.map(|(_, s)| s.id), Some(routed.id));
        let context = SelectionContext {
            native_authority: None,
            actor_observation: None,
            prepared_policy: None,
            definition_fence: None,
            request_id: uuid::Uuid::new_v4(),
            station: root.clone(),
            scope: JobScope::All,
            active_workflows: BTreeMap::new(),
            tree_selection: Some(TreeSelection {
                inputs: inputs.clone(),
                executor: executor.clone(),
            }),
            validated_job: job.clone(),
            validated_step: routed.clone(),
        };
        assert!(
            context.revalidate(&packets, before).is_ok(),
            "the adapter's revalidation asks the door's question"
        );
    }

    fn fixture() -> (StationSpec, Job, Step) {
        let now = chrono::DateTime::<chrono::Utc>::UNIX_EPOCH;
        let mut station = StationSpec::draft(
            "company",
            "Company",
            crate::StationKind::Group,
            crate::station_queue::StationPredicate {
                tags_any: vec!["station:company".into()],
                ..Default::default()
            },
            now,
        );
        station.status = crate::registry::WorkflowStatus::Active;
        station.version = 1;
        station.id = Some(uuid::Uuid::new_v4().to_string());
        let mut job = Job::new(
            "fixture",
            boss_core::job::Subject::new("custom", "fixture"),
            "A tree packet",
            "emp-owner",
            boss_core::job::Priority::Standard,
            now.date_naive(),
        );
        job.status = JobStatus::Open;
        let mut step = Step::new(job.id, "task", "Work", 0);
        step.spec_slug = Some("work".into());
        step.status = StepStatus::Ready;
        step.metadata[crate::station_tree::AT_KEY] = serde_json::json!(station.id);
        (station, job, step)
    }

    #[test]
    fn a_tree_root_pulls_an_addressed_step_without_a_predicate_step_clause() {
        let (station, job, step) = fixture();
        let selected = head(
            &station,
            &JobScope::All,
            &BTreeMap::new(),
            &[(job, vec![step.clone()])],
            at(),
        );
        assert_eq!(
            selected
                .as_ref()
                .ok()
                .and_then(|row| row.as_ref())
                .map(|(_, step)| step.id),
            Some(step.id),
            "a declared tree root has tag predicates and step addresses, not a projected predicate.step: {selected:?}",
        );
    }

    /// The pull agrees with the queue (backlog 205ce78a): a build a
    /// CHANGES verdict returned to its station is the head ahead of an
    /// OLDER fresh build of the same priority. It never crosses a rank
    /// (backlog 8756ed61; design 374a5dac, David 2026-12-12, retiring
    /// backlog 544984e5's lift of a CHANGES repair a level up): an urgent
    /// fresh build heads a standard repair of either kind, so a free
    /// builder's pull drains the urgent band first.
    #[test]
    fn a_pull_takes_a_returned_repair_before_older_fresh_work_of_its_priority() {
        let (station, fresh, fresh_step) = fixture();
        let packet = |priority, opened: chrono::NaiveDate, note: Option<&str>| {
            let mut job = fresh.clone();
            job.id = boss_core::job::JobId::new();
            job.priority = priority;
            job.opened_on = opened;
            let mut step = fresh_step.clone();
            step.id = boss_core::job::StepId::new();
            step.job_id = job.id;
            if let Some(key) = note {
                step.metadata[key] = serde_json::json!({"review": "5eed5eed"});
            }
            (job, vec![step])
        };
        let later = fresh.opened_on + chrono::Days::new(3);
        let changes = Some(crate::station_queue::RETURNED_FOR_CHANGES);
        let returned = packet(boss_core::job::Priority::Standard, later, changes);
        let pulled = |packets: &[(Job, Vec<Step>)]| {
            head(&station, &JobScope::All, &BTreeMap::new(), packets, at())
                .unwrap()
                .map(|(job, _)| job.id)
        };
        let both = [(fresh.clone(), vec![fresh_step.clone()]), returned.clone()];
        assert_eq!(pulled(&both), Some(returned.0.id), "the repair first");
        let urgent = packet(boss_core::job::Priority::Urgent, later, None);
        let all = [both[0].clone(), returned, urgent.clone()];
        assert_eq!(
            pulled(&all),
            Some(urgent.0.id),
            "a CHANGES repair keeps its item's rank, behind the urgent build"
        );
        let red = Some(crate::station_queue::RETURNED_FOR_RED);
        let red = packet(boss_core::job::Priority::Standard, later, red);
        let reds = [both[0].clone(), red, urgent.clone()];
        assert_eq!(
            pulled(&reds),
            Some(urgent.0.id),
            "a red re-gate's repair keeps its item's rank"
        );
    }

    /// WHAT URGENT WORK WAITS ON HEADS THE PULL (backlog 95c4b516). The
    /// urgent packet waits, so it competes for nothing; the standard one it
    /// needs goes before older standard work, by a flat pull and a robot's
    /// tree pull alike, and only while the urgent one waits.
    #[test]
    fn a_pull_takes_what_urgent_work_waits_on_before_older_standard_work() {
        let (root, older, older_step, inputs, executor) = tree_fixture();
        let later = older.opened_on + chrono::Days::new(3);
        let packet = |priority, waits_on: Option<&Job>| {
            let mut job = older.clone();
            job.id = boss_core::job::JobId::new();
            (job.priority, job.opened_on) = (priority, later);
            if let Some(blocker) = waits_on {
                job.metadata = serde_json::json!({"waiting_on": blocker.id.to_string()});
            }
            let mut step = Step::new(job.id, "task", "Work", 0);
            step.spec_slug = older_step.spec_slug.clone();
            step.status = StepStatus::Ready;
            step.metadata = older_step.metadata.clone();
            (job, vec![step])
        };
        let needed = packet(boss_core::job::Priority::Standard, None);
        let urgent = packet(boss_core::job::Priority::Urgent, Some(&needed.0));
        let oldest = (older.clone(), vec![older_step.clone()]);
        let mut closed = urgent.clone();
        closed.0.status = JobStatus::Closed;
        for (lender, first) in [(&urgent, needed.0.id), (&closed, older.id)] {
            let packets = [oldest.clone(), needed.clone(), lender.clone()];
            let tree = head_in_tree(
                &root,
                &JobScope::All,
                &BTreeMap::new(),
                &packets,
                &inputs,
                &executor,
                at(),
            )
            .unwrap();
            assert_eq!(tree.map(|(job, _)| job.id), Some(first), "tree pull");
            let mut placed = packets.clone();
            for (_, steps) in &mut placed {
                steps[0].metadata[crate::station_tree::AT_KEY] = serde_json::json!(root.id);
            }
            let flat = head(&root, &JobScope::All, &BTreeMap::new(), &placed, at()).unwrap();
            assert_eq!(flat.map(|(job, _)| job.id), Some(first), "flat pull");
        }
        // The needed step is startable work of the urgent band, so a robot
        // is offered nothing below it.
        let packets = [oldest, needed, urgent];
        let population = competitors_in_tree(
            &root,
            &JobScope::All,
            &BTreeMap::new(),
            &packets,
            &inputs,
            &executor,
            at(),
            false,
        )
        .unwrap();
        assert_eq!(population.eligible.len(), 1);
        assert_eq!(population.withheld.map(|w| w.withheld), Some(1));
    }

    #[test]
    fn a_tree_packet_with_several_ready_steps_pulls_the_first_step_in_order() {
        let (station, job, mut first) = fixture();
        first.sort_order = 1;
        let mut second = Step::new(job.id, "task", "Second", 2);
        second.status = StepStatus::Ready;
        second.metadata = first.metadata.clone();
        let selected = head(
            &station,
            &JobScope::All,
            &BTreeMap::new(),
            &[(job, vec![second, first.clone()])],
            at(),
        )
        .expect("a tree station routes steps, not an ambiguous projected clause");
        assert_eq!(selected.map(|(_, step)| step.id), Some(first.id));
    }

    fn tree_fixture() -> (StationSpec, Job, Step, TreePullInputs, PullExecutor) {
        let (root, job, mut step) = fixture();
        step.metadata = serde_json::json!({
            "agent_profile":"builder", "agent_model":"launch-model",
            "agent_budget_usd":5.0, "agent_effort":"high",
        });
        let mut child = root.clone();
        child.id = Some(uuid::Uuid::new_v4().to_string());
        child.name = "engineering".into();
        child.parent = root.id.clone();
        let protocol = crate::registry::WorkflowSpec::platform_seed(
            "fixture",
            "Fixture",
            "test",
            vec!["custom".into()],
            vec![crate::registry::StepSpec {
                title: "work".into(),
                title_template: "Work".into(),
                kind: "task".into(),
                ready_when: "true".into(),
                executor: Some("model:sol".into()),
                metadata_defaults: serde_json::json!({"at":child.id}),
                ..Default::default()
            }],
        );
        let inputs = TreePullInputs {
            stations: vec![root.clone(), child],
            protocols: vec![protocol],
            feed_stop: None,
            declined: Default::default(),
        };
        let executor = PullExecutor {
            ids: vec!["agent-test".into()],
            roles: vec!["engineering-agent".into()],
            model: Some("actual-sol-model".into()),
            model_class: Some("sol".into()),
            run_agents: None,
            repair_reviewers: Default::default(),
        };
        (root, job, step, inputs, executor)
    }

    #[test]
    fn a_root_pulls_a_descendant_address_from_the_pinned_protocol() {
        let (root, job, step, inputs, executor) = tree_fixture();
        let selected = head_in_tree(
            &root,
            &JobScope::All,
            &BTreeMap::new(),
            &[(job, vec![step.clone()])],
            &inputs,
            &executor,
            at(),
        )
        .expect("declared tree and pinned address are readable");
        assert_eq!(selected.map(|(_, step)| step.id), Some(step.id));
    }

    #[test]
    fn urgent_station_candidates_match_scope_and_native_eligibility() {
        let (_, _, _, (job, mut step), inputs, executor) = urgent_fixture();
        step.assignee_id = None;
        let candidates = |step: Step, claimable: bool| {
            unnamed_urgent_candidates(
                &[(job.clone(), vec![step])],
                &JobScope::All,
                &BTreeMap::new(),
                &inputs,
                &executor,
                &["operations".into()],
                at(),
                |_, _| claimable,
            )
            .unwrap()
        };
        assert_eq!(
            candidates(step.clone(), true)[0]["job_id"],
            job.id.to_string()
        );
        assert!(candidates(step.clone(), false).is_empty());
        step.metadata["authority_role"] = serde_json::json!("another-role");
        assert!(candidates(step, true).is_empty());
    }

    #[test]
    fn explicitly_addressed_urgent_candidates_only_read_the_served_subtree() {
        let (_, _, _, (job, mut step), inputs, executor) = urgent_fixture();
        step.assignee_id = None;
        let before = crate::station_tree::SUBTREE_READS.get();
        let candidates = unnamed_urgent_candidates(
            &[(job.clone(), vec![step])],
            &JobScope::All,
            &BTreeMap::new(),
            &inputs,
            &executor,
            &[],
            at(),
            |_, _| true,
        )
        .unwrap();
        assert_eq!(candidates[0]["job_id"], job.id.to_string());
        assert_eq!(crate::station_tree::SUBTREE_READS.get() - before, 1);
    }

    #[test]
    fn unaddressed_candidates_share_the_claim_tree() {
        let (_, job, step, mut inputs, executor) = tree_fixture();
        inputs.protocols[0].steps[0].metadata_defaults = serde_json::json!({});
        let child = &inputs.stations[1];
        let packets: Vec<Packet> = (0..5)
            .map(|_| {
                let mut job = job.clone();
                job.id = boss_core::job::JobId::new();
                let mut step = step.clone();
                step.id = boss_core::job::StepId::new();
                step.job_id = job.id;
                (job, vec![step])
            })
            .collect();
        let before = crate::station_tree::SUBTREE_READS.get();
        assert_eq!(pull_at(child, &packets, &inputs, &executor).unwrap(), None);
        // One subtree for the station being pulled, then one per row
        // shared by all five candidates.
        assert_eq!(
            crate::station_tree::SUBTREE_READS.get() - before,
            1 + inputs.stations.len()
        );
    }

    #[test]
    fn urgent_station_candidate_with_an_unreadable_pin_is_not_an_empty_station() {
        let (_, _, _, (mut job, mut step), inputs, executor) = urgent_fixture();
        job.workflow_version += 1;
        step.assignee_id = None;
        let result = unnamed_urgent_candidates(
            &[(job, vec![step])],
            &JobScope::All,
            &BTreeMap::new(),
            &inputs,
            &executor,
            &[],
            at(),
            |_, _| true,
        );
        assert!(matches!(result, Err(error) if error.to_string().contains("pinned protocol")));
    }

    /// ONE PACKET REFUSED EVERY SEAT (backlog 21258ad8, review 293351c8
    /// A1): the read failed whole over an unreadable pin, also for a
    /// caller whose role the packet's step does not admit, and with it
    /// every named ordinary start. Work that reads is still answered.
    #[test]
    fn an_unreadable_pin_on_a_step_the_caller_could_never_take_refuses_nothing() {
        let (_, _, _, (job, mut step), inputs, executor) = urgent_fixture();
        step.assignee_id = None;
        let mut unread = job.clone();
        unread.id = boss_core::job::JobId::new();
        unread.workflow_version += 1;
        let mut foreign = step.clone();
        foreign.id = boss_core::job::StepId::new();
        foreign.job_id = unread.id;
        foreign.metadata["authority_role"] = serde_json::json!("another-role");
        let rows = unnamed_urgent_candidates(
            &[(unread, vec![foreign]), (job.clone(), vec![step])],
            &JobScope::All,
            &BTreeMap::new(),
            &inputs,
            &executor,
            &[],
            at(),
            |_, _| true,
        )
        .unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["job_id"], job.id.to_string());
    }

    #[test]
    fn a_carried_build_waits_until_its_car_needs_repair_or_leaves() {
        let (station, mut item, mut build, mut inputs, executor) = tree_fixture();
        item.kind = "backlog-item".into();
        inputs.protocols[0].kind = item.kind.clone();
        inputs.protocols[0].steps[0].title = crate::car::BUILD_SLUG.into();
        build.spec_slug = Some(crate::car::BUILD_SLUG.into());
        build.metadata[crate::station_tree::AT_KEY] = serde_json::json!(station.id);
        let mut car = item.clone();
        car.id = boss_core::job::JobId::new();
        car.kind = crate::regions::CAR_KIND.into();
        let mut car_protocol = inputs.protocols[0].clone();
        car_protocol.kind = car.kind.clone();
        inputs.protocols.push(car_protocol);
        let mut review = Step::new(car.id, "task", "Open for review", 0);
        review.spec_slug = Some(crate::car::REVIEW_SLUG.into());
        review.status = StepStatus::Active;
        let judged = "a".repeat(40);
        let repaired = "b".repeat(40);
        let pull = |car: &Job, review: &Step, build: &Step| {
            let packets = [
                (item.clone(), vec![build.clone()]),
                (car.clone(), vec![review.clone()]),
            ];
            let native = pull_at(&station, &packets, &inputs, &executor).unwrap();
            let flat = head(&station, &JobScope::All, &BTreeMap::new(), &packets, at())
                .unwrap()
                .map(|(_, step)| step.id);
            assert_eq!(
                native, flat,
                "both station pulls judge the same carried build"
            );
            native
        };
        let step_id = build.id;
        car.metadata = serde_json::json!({ crate::car::PARTIAL_ITEM: item.id });
        assert_eq!(
            pull(&car, &review, &build),
            Some(step_id),
            "a partial car leaves more work"
        );
        car.metadata[crate::car::ITEM_WAITS] = serde_json::json!(true);
        assert_eq!(
            pull(&car, &review, &build),
            None,
            "a partial car whose item waits for it carries the build"
        );
        car.metadata["merged"] = serde_json::json!("true");
        assert_eq!(
            pull(&car, &review, &build),
            Some(step_id),
            "once the car has landed the rest can be built, proven or not"
        );
        car.metadata["merged"] = serde_json::Value::Null;
        car.metadata[crate::car_editor::EDITORS] = serde_json::json!([{"sha": judged}]);
        let mut sent_back = build.clone();
        sent_back.metadata[crate::station_queue::RETURNED_FOR_CHANGES] =
            serde_json::json!({"car": car.id, "head": judged});
        assert_eq!(
            pull(&car, &review, &sent_back),
            Some(step_id),
            "a partial car sent back for CHANGES owes its repair"
        );

        car.metadata = serde_json::json!({ crate::car::BACKLOG_ITEM: item.id });
        assert_eq!(
            pull(&car, &review, &build),
            None,
            "the closing car carries the build"
        );

        car.metadata = serde_json::json!({ crate::car::ALSO_ANSWERS: [item.id] });
        assert_eq!(
            pull(&car, &review, &build),
            None,
            "an additional answer also carries the build"
        );

        car.metadata = serde_json::json!({ crate::car::BACKLOG_ITEM: item.id });
        car.metadata[crate::car_editor::EDITORS] = serde_json::json!([{"sha": judged}]);
        build.metadata[crate::station_queue::RETURNED_FOR_CHANGES] =
            serde_json::json!({"car": car.id, "head": judged});
        assert_eq!(
            pull(&car, &review, &build),
            Some(step_id),
            "the current CHANGES owes a repair"
        );

        car.metadata[crate::car_editor::EDITORS] = serde_json::json!([{"sha": repaired}]);
        assert_eq!(
            pull(&car, &review, &build),
            None,
            "a new head ends the old return"
        );
        car.metadata[crate::dock_red::BASE_REGATE] = serde_json::json!({
            "head": repaired, "red": {"gate_run": "red", "head": repaired, "returned": true}
        });
        build.metadata[crate::station_queue::RETURNED_FOR_RED] =
            serde_json::json!({"car": car.id, "gate_run": {"id": "red"}});
        assert_eq!(
            pull(&car, &review, &build),
            Some(step_id),
            "a current returned dock red is a repair"
        );
        car.metadata[crate::dock_red::BASE_REGATE]["head"] = serde_json::json!(judged);
        assert_eq!(
            pull(&car, &review, &build),
            None,
            "a later re-gate supersedes a returned dock red"
        );

        car.status = JobStatus::Closed;
        assert_eq!(
            pull(&car, &review, &build),
            Some(step_id),
            "a closed car no longer waits"
        );
    }

    /// The robot's standard step at `engineering`, and an URGENT packet of
    /// another kind addressed to its sibling `operations` whose ready step
    /// is nominated to the robot — the live shape of 2026-12-10/11, an
    /// urgent triage nominated to a seat while its station offered builds.
    #[allow(clippy::type_complexity)]
    pub(crate) fn urgent_fixture() -> (
        StationSpec,
        StationSpec,
        (Job, Step),
        (Job, Step),
        TreePullInputs,
        PullExecutor,
    ) {
        let (root, job, step, mut inputs, executor) = tree_fixture();
        let child = inputs.stations[1].clone();
        let mut sibling = child.clone();
        sibling.id = Some(uuid::Uuid::new_v4().to_string());
        sibling.name = "operations".into();
        let mut protocol = inputs.protocols[0].clone();
        protocol.kind = "urgent-fixture".into();
        protocol.steps[0].metadata_defaults = serde_json::json!({"at": sibling.id});
        inputs.stations.push(sibling);
        inputs.protocols.push(protocol);
        let mut urgent = job.clone();
        urgent.id = boss_core::job::JobId::new();
        urgent.kind = "urgent-fixture".into();
        urgent.priority = boss_core::job::Priority::Urgent;
        let mut nominated = step.clone();
        nominated.id = boss_core::job::StepId::new();
        nominated.job_id = urgent.id;
        nominated.assignee_id = Some(executor.ids[0].clone());
        (
            root,
            child,
            (job, step),
            (urgent, nominated),
            inputs,
            executor,
        )
    }

    fn pull_at(
        station: &StationSpec,
        packets: &[(Job, Vec<Step>)],
        inputs: &TreePullInputs,
        executor: &PullExecutor,
    ) -> Result<Option<boss_core::job::StepId>, JobsError> {
        head_in_tree(
            station,
            &JobScope::All,
            &BTreeMap::new(),
            packets,
            inputs,
            executor,
            at(),
        )
        .map(|head| head.map(|(_, step)| step.id))
    }

    /// The urgent step a station says withheld all its work, as
    /// `(step, how many it withheld)`; `None` for any other answer.
    fn withheld_at(
        station: &StationSpec,
        packets: &[(Job, Vec<Step>)],
        inputs: &TreePullInputs,
        executor: &PullExecutor,
    ) -> Option<(boss_core::job::StepId, usize)> {
        match pull_at(station, packets, inputs, executor) {
            Err(JobsError::WithheldForUrgent(pull)) => {
                assert_eq!(pull.station, station.name);
                Some((pull.work.step_id, pull.work.withheld))
            }
            _ => None,
        }
    }

    /// URGENT FIRST IN THE SELECTOR (design 9115467d Q1, backlog
    /// 68d70af5). A robot holding a ready urgent step nominated to it is
    /// offered no standard step: its seat refuses naming that step (review
    /// 4467fdcf F1), so no claim and no release are written for the door
    /// to refuse, and the company root — the last station an unnamed pull
    /// asks — offers the urgent step. The adapters' revalidation asks the
    /// same question.
    #[test]
    fn a_robot_holding_urgent_work_is_offered_no_standard_step() {
        let (root, child, standard, urgent, inputs, executor) = urgent_fixture();
        let alone = [(standard.0.clone(), vec![standard.1.clone()])];
        assert_eq!(
            pull_at(&child, &alone, &inputs, &executor).unwrap(),
            Some(standard.1.id),
            "control: with nothing urgent its seat offers the standard step"
        );
        let both = [
            (standard.0.clone(), vec![standard.1.clone()]),
            (urgent.0.clone(), vec![urgent.1.clone()]),
        ];
        assert_eq!(
            withheld_at(&child, &both, &inputs, &executor),
            Some((urgent.1.id, 1)),
            "the seat offers no standard step while urgent work is the robot's to start"
        );
        assert_eq!(
            pull_at(&root, &both, &inputs, &executor).unwrap(),
            Some(urgent.1.id),
            "the root offers the urgent step itself"
        );
        let context = SelectionContext {
            native_authority: None,
            actor_observation: None,
            prepared_policy: None,
            definition_fence: None,
            request_id: uuid::Uuid::new_v4(),
            station: child.clone(),
            scope: JobScope::All,
            active_workflows: BTreeMap::new(),
            tree_selection: Some(TreeSelection {
                inputs: inputs.clone(),
                executor: executor.clone(),
            }),
            validated_job: standard.0.clone(),
            validated_step: standard.1.clone(),
        };
        assert!(context.revalidate(&alone, at()).is_ok());
        assert!(
            matches!(
                context.revalidate(&both, at()),
                Err(JobsError::SelectionConflict(_))
            ),
            "urgent work nominated between prepare and commit refuses the standard claim"
        );
        // A receipt says what its offer passed over, one step and a count
        // (review 4467fdcf F3), and says nothing when nothing was.
        let withheld = |context: &SelectionContext, packets: &[(Job, Vec<Step>)]| {
            context.revalidated_evidence(packets, at()).unwrap()["population_read"]
                .get("withheld_for_urgent")
                .cloned()
        };
        assert_eq!(withheld(&context, &alone), None);
        let at_the_root = SelectionContext {
            station: root.clone(),
            validated_job: urgent.0.clone(),
            validated_step: urgent.1.clone(),
            ..context.clone()
        };
        assert_eq!(
            withheld(&at_the_root, &both),
            Some(serde_json::json!({
                "withheld": 1,
                "job_id": urgent.0.id,
                "step_id": urgent.1.id,
                "step": urgent.1.spec_slug,
            }))
        );
        // A person's pull is not judged: the door is `boss dispatch`'s.
        let person = PullExecutor {
            model: None,
            model_class: None,
            ..executor.clone()
        };
        let person_inputs = TreePullInputs {
            protocols: inputs
                .protocols
                .iter()
                .cloned()
                .map(|mut row| {
                    row.steps[0].executor = None;
                    row
                })
                .collect(),
            ..inputs.clone()
        };
        assert_eq!(
            pull_at(&child, &both, &person_inputs, &person).unwrap(),
            Some(standard.1.id)
        );
    }

    #[test]
    fn unnamed_urgent_work_at_a_served_station_withholds_standard_work() {
        let (root, child, standard, mut urgent, inputs, executor) = urgent_fixture();
        urgent.1.assignee_id = None;
        let alone = [(standard.0.clone(), vec![standard.1.clone()])];
        let both = [alone[0].clone(), (urgent.0.clone(), vec![urgent.1.clone()])];
        assert_eq!(
            withheld_at(&child, &both, &inputs, &executor),
            Some((urgent.1.id, 1)),
            "a ready urgent step at a sibling station does not need a nomination"
        );
        assert_eq!(
            pull_at(&root, &both, &inputs, &executor).unwrap(),
            Some(urgent.1.id),
            "the root offers the waiting step without assigning it in advance"
        );
        let mut restricted = inputs.clone();
        restricted.stations[2].capability = Some(crate::stations::StationCapability {
            roles: vec!["another-role".into()],
            ..Default::default()
        });
        assert_eq!(
            pull_at(&child, &both, &restricted, &executor).unwrap(),
            Some(standard.1.id),
            "a station the robot cannot serve does not hold its standard work"
        );
        let reviewer = PullExecutor {
            repair_reviewers: BTreeMap::from([(
                urgent.1.id.to_string(),
                Some(executor.ids.clone()),
            )]),
            ..executor.clone()
        };
        assert_eq!(
            pull_at(&child, &both, &inputs, &reviewer).unwrap(),
            Some(standard.1.id),
            "the reviewer excluded from an urgent repair is not held back by it"
        );

        let context = SelectionContext {
            native_authority: None,
            actor_observation: None,
            prepared_policy: None,
            definition_fence: None,
            request_id: uuid::Uuid::new_v4(),
            station: child,
            scope: JobScope::All,
            active_workflows: BTreeMap::new(),
            tree_selection: Some(TreeSelection { inputs, executor }),
            validated_job: standard.0,
            validated_step: standard.1,
        };
        assert!(context.revalidate(&alone, at()).is_ok());
        assert!(matches!(
            context.revalidate(&both, at()),
            Err(JobsError::SelectionConflict(_))
        ));
    }

    #[test]
    fn downstream_work_can_pass_an_unnamed_urgent_build_at_a_stopped_feed() {
        let (_, child, (standard, mut review), (urgent, mut build), inputs, executor) =
            urgent_fixture();
        review.metadata["agent_profile"] = serde_json::json!("reviewer");
        build.assignee_id = None;
        let packets = [(standard, vec![review.clone()]), (urgent, vec![build])];
        let select = |stopped| {
            competitors_in_tree(
                &child,
                &JobScope::All,
                &BTreeMap::new(),
                &packets,
                &inputs,
                &executor,
                at(),
                stopped,
            )
            .unwrap()
            .eligible
        };
        assert!(select(false).is_empty(), "an unread feed keeps urgency");
        assert_eq!(select(true)[0].1.id, review.id);
    }

    /// A car is as urgent as its item, as the door ranks it (review
    /// e22dd1c6 F1): its nominated step holds standard work back, and as
    /// a candidate it is offered while other urgent work is held.
    #[test]
    fn a_car_of_an_urgent_item_ranks_urgent_in_the_selector() {
        let (_, child, standard, urgent, mut inputs, executor) = urgent_fixture();
        let mut car_protocol = inputs.protocols[1].clone();
        car_protocol.kind = crate::regions::CAR_KIND.into();
        inputs.protocols.push(car_protocol);
        let mut item = urgent.0.clone();
        item.id = boss_core::job::JobId::new();
        let mut car = urgent.0.clone();
        car.id = boss_core::job::JobId::new();
        car.kind = crate::regions::CAR_KIND.into();
        car.priority = boss_core::job::Priority::Standard;
        car.metadata = serde_json::json!({ crate::car::PARTIAL_ITEM: item.id.to_string() });
        let mut car_step = urgent.1.clone();
        car_step.id = boss_core::job::StepId::new();
        car_step.job_id = car.id;
        let packets = [
            (standard.0.clone(), vec![standard.1.clone()]),
            (item.clone(), vec![]),
            (car.clone(), vec![car_step.clone()]),
        ];
        assert_eq!(
            withheld_at(&child, &packets, &inputs, &executor),
            Some((packets[2].1[0].id, 1)),
            "a car of an urgent item, nominated to the robot, holds standard work back"
        );
        let mut standard_item = item.clone();
        standard_item.priority = boss_core::job::Priority::Standard;
        let unheld = [
            (standard.0.clone(), vec![standard.1.clone()]),
            (standard_item, vec![]),
            (car, vec![car_step]),
        ];
        assert_eq!(
            pull_at(&child, &unheld, &inputs, &executor).unwrap(),
            Some(standard.1.id),
            "a car of a standard item is standard work"
        );
    }

    /// What the door would not count, the selector does not count either,
    /// so a seat is never starved by urgent work nobody may start from it.
    #[test]
    fn urgent_work_the_door_would_not_count_holds_nothing_back() {
        let (_, child, standard, urgent, inputs, executor) = urgent_fixture();
        let offered =
            |urgent: (Job, Step), extra: Vec<(Job, Vec<Step>)>, inputs: &TreePullInputs| {
                let mut packets = vec![
                    (standard.0.clone(), vec![standard.1.clone()]),
                    (urgent.0, vec![urgent.1]),
                ];
                packets.extend(extra);
                pull_at(&child, &packets, inputs, &executor).unwrap()
            };
        let with = |edit: &dyn Fn(&mut Job, &mut Step)| {
            let (mut job, mut step) = urgent.clone();
            edit(&mut job, &mut step);
            (job, step)
        };
        let cases: Vec<(&str, (Job, Step))> = vec![
            (
                "unnamed and addressed outside the station tree",
                with(&|_, s| {
                    s.assignee_id = None;
                    s.metadata[crate::station_tree::AT_KEY] = serde_json::json!("unknown");
                }),
            ),
            (
                "unnamed and reserved for a role this robot cannot serve",
                with(&|_, s| {
                    s.assignee_id = None;
                    s.metadata["authority_role"] = serde_json::json!("another-role");
                }),
            ),
            (
                "unnamed and guarded by a dedicated executor credential",
                with(&|_, s| {
                    s.assignee_id = None;
                    s.metadata[crate::credential_executor::KEY] = serde_json::json!("agent-other");
                }),
            ),
            (
                "nominated to someone else",
                with(&|_, s| s.assignee_id = Some("agent-other".into())),
            ),
            ("not ready", with(&|_, s| s.status = StepStatus::Pending)),
            (
                "standard",
                with(&|j, _| j.priority = boss_core::job::Priority::Standard),
            ),
            (
                "its packet waits on another",
                with(&|j, _| {
                    j.metadata = serde_json::json!({"waiting_on": uuid::Uuid::new_v4().to_string()})
                }),
            ),
            (
                "human_only, an exit only the door's rule row judges",
                with(&|_, s| s.metadata["human_only"] = serde_json::json!(true)),
            ),
            (
                "returned for a red gate, an exit only the door's rule row judges",
                with(&|_, s| s.metadata["returned_for_red"] = serde_json::json!({"gate": "g"})),
            ),
            (
                "its step declares no agent block",
                with(&|_, s| s.metadata = serde_json::json!({})),
            ),
        ];
        for (why, case) in cases {
            assert_eq!(
                offered(case, vec![], &inputs),
                Some(standard.1.id),
                "an urgent step {why} holds nothing back"
            );
        }
        let mut declined = inputs.clone();
        declined.declined.insert(*urgent.0.id.inner().as_uuid());
        assert_eq!(
            offered(urgent.clone(), vec![], &declined),
            Some(standard.1.id),
            "a packet this pull declined holds nothing back"
        );
        let mut car = standard.0.clone();
        car.id = boss_core::job::JobId::new();
        car.kind = crate::regions::CAR_KIND.into();
        car.metadata = serde_json::json!({ crate::car::BACKLOG_ITEM: urgent.0.id.to_string() });
        let mut parked = Step::new(car.id, "task", "Open for review", 0);
        parked.spec_slug = Some(crate::car::REVIEW_SLUG.into());
        parked.status = StepStatus::Active;
        let mut inputs = inputs;
        inputs.protocols[1].kind = "backlog-item".into();
        inputs.protocols[1].steps[0].title = crate::car::BUILD_SLUG.into();
        let mut carried_urgent = urgent.clone();
        carried_urgent.0.kind = "backlog-item".into();
        carried_urgent.1.spec_slug = Some(crate::car::BUILD_SLUG.into());
        assert_eq!(
            offered(carried_urgent, vec![(car, vec![parked])], &inputs),
            Some(standard.1.id),
            "an item an open car already carries holds nothing back"
        );
    }

    /// FAIL CLOSED: urgent work whose startability cannot be judged — its
    /// exact pinned protocol is unavailable — never lets the selector
    /// offer standard work over it.
    #[test]
    fn an_unjudgeable_urgent_step_never_lets_standard_work_through() {
        let (_, child, standard, mut urgent, inputs, executor) = urgent_fixture();
        urgent.0.workflow_version += 1;
        let packets = [
            (standard.0.clone(), vec![standard.1.clone()]),
            (urgent.0.clone(), vec![urgent.1.clone()]),
        ];
        assert_eq!(
            withheld_at(&child, &packets, &inputs, &executor),
            Some((urgent.1.id, 1)),
            "standard work is withheld over unjudgeable urgent work, and the step is named"
        );
    }

    #[test]
    fn tree_selection_isolates_an_unavailable_pin() {
        let (station, job, step, inputs, executor) = tree_fixture();
        let (_, mut rival, mut rival_step) = fixture();
        rival.priority = boss_core::job::Priority::Urgent;
        rival.workflow_version = job.workflow_version + 1;
        rival_step.metadata = step.metadata.clone();
        let prepared = (job.clone(), vec![step.clone()]);
        let fresh = (rival.clone(), vec![rival_step.clone()]);
        let active = BTreeMap::from([(job.kind.clone(), inputs.protocols[0].clone())]);
        let select = |packets: &[(Job, Vec<Step>)]| {
            head_in_tree(
                &station,
                &JobScope::All,
                &active,
                packets,
                &inputs,
                &executor,
                at(),
            )
        };
        let selected = select(std::slice::from_ref(&prepared)).unwrap();
        assert_eq!(selected, Some((job.clone(), step.clone())));

        let context = SelectionContext {
            native_authority: None,
            actor_observation: None,
            prepared_policy: None,
            definition_fence: None,
            request_id: uuid::Uuid::new_v4(),
            station: station.clone(),
            scope: JobScope::All,
            active_workflows: active.clone(),
            tree_selection: Some(TreeSelection {
                inputs: inputs.clone(),
                executor: executor.clone(),
            }),
            validated_job: job.clone(),
            validated_step: step.clone(),
        };
        let fresh_population = [prepared.clone(), fresh.clone()];
        let evidence = context
            .revalidated_evidence(&fresh_population, at())
            .unwrap();
        assert_eq!(evidence["population_read"]["competing"], 1);
        assert_eq!(evidence["population_read"]["skipped_unavailable_pin"], 1);
        assert_eq!(
            evidence["population_read"]["unavailable_pins"],
            serde_json::json!([format!("{}@v{}", rival.kind, rival.workflow_version)])
        );
        assert_eq!(select(&fresh_population).unwrap(), selected);

        rival.workflow_version = job.workflow_version;
        let known_rival = [prepared.clone(), (rival.clone(), vec![rival_step.clone()])];
        assert_eq!(select(&known_rival).unwrap(), Some((rival, rival_step)));
        assert!(context.revalidate(&known_rival, at()).is_err());
        let mut changed_definition = inputs.protocols[0].clone();
        changed_definition.steps[0].executor = None;
        assert!(validate_tree_protocols(&context, &[changed_definition]).is_err());
        let mut repinned = prepared;
        repinned.0.workflow_version += 1;
        assert!(context.revalidate(&[repinned], at()).is_err());
    }

    #[test]
    fn tree_selection_distinguishes_unreadable_pins_from_an_empty_station() {
        let (station, mut job, step, inputs, executor) = tree_fixture();
        job.workflow_version += 1;
        let pin = format!("{}@v{}", job.kind, job.workflow_version);
        let scope = JobScope::OwnerIs(job.owner_id.clone());
        let select = |packets: &[(Job, Vec<Step>)]| {
            head_in_tree(
                &station,
                &scope,
                &BTreeMap::new(),
                packets,
                &inputs,
                &executor,
                at(),
            )
        };
        let (_, mut hidden, hidden_step) = fixture();
        hidden.owner_id = "different-owner".into();
        hidden.workflow_version += 2;
        let hidden_pin = format!("{}@v{}", hidden.kind, hidden.workflow_version);
        let hidden_packet = (hidden, vec![hidden_step]);
        assert_eq!(select(std::slice::from_ref(&hidden_packet)).unwrap(), None);
        assert!(matches!(
            select(&[hidden_packet, (job, vec![step])]),
            Err(JobsError::SelectionConflict(reason))
                if reason.contains(&pin) && !reason.contains(&hidden_pin)
        ));
    }

    #[test]
    fn tree_selection_bounds_pin_names_without_losing_the_packet_count() {
        let (station, job, step, inputs, executor) = tree_fixture();
        let mut packets: Vec<_> = (2..=11)
            .rev()
            .chain([2])
            .map(|version| {
                let (_, mut job, step) = fixture();
                job.workflow_version = version;
                (job, vec![step])
            })
            .collect();
        let (_, mut long_kind, long_step) = fixture();
        long_kind.kind = "x".repeat(129);
        packets.push((long_kind, vec![long_step]));
        let expected = serde_json::json!(
            (2..=9)
                .map(|version| format!("fixture@v{version}"))
                .collect::<Vec<_>>()
        );
        let context = SelectionContext {
            native_authority: None,
            actor_observation: None,
            prepared_policy: None,
            definition_fence: None,
            request_id: uuid::Uuid::new_v4(),
            station,
            scope: JobScope::All,
            active_workflows: BTreeMap::new(),
            tree_selection: Some(TreeSelection { inputs, executor }),
            validated_job: job.clone(),
            validated_step: step.clone(),
        };
        packets.push((job, vec![step]));
        for _ in 0..2 {
            let evidence = context.revalidated_evidence(&packets, at()).unwrap();
            assert_eq!(evidence["population_read"]["competing"], 1);
            assert_eq!(evidence["population_read"]["skipped_unavailable_pin"], 12);
            assert_eq!(evidence["population_read"]["unavailable_pins"], expected);
            assert_eq!(
                evidence["population_read"]["unavailable_pin_names_omitted"],
                true
            );
            packets.reverse();
        }
    }

    #[test]
    fn a_robot_can_pull_unaddressed_legacy_work_only_from_the_root() {
        let (root, job, step, mut inputs, executor) = tree_fixture();
        inputs.protocols[0].steps[0].metadata_defaults = serde_json::json!({});
        inputs.protocols[0].metadata = serde_json::json!({});
        for (station, expected) in [(&root, Some(step.id)), (&inputs.stations[1], None)] {
            let picked = head_in_tree(
                station,
                &JobScope::All,
                &BTreeMap::new(),
                &[(job.clone(), vec![step.clone()])],
                &inputs,
                &executor,
                at(),
            )
            .expect("root fallback uses the declared tree");
            assert_eq!(picked.map(|(_, step)| step.id), expected);
        }
        inputs.protocols[0].steps[0].metadata_defaults = serde_json::json!({"at":"missing"});
        assert!(
            head_in_tree(
                &root,
                &JobScope::All,
                &BTreeMap::new(),
                &[(job, vec![step])],
                &inputs,
                &executor,
                at(),
            )
            .unwrap()
            .is_none(),
            "an invalid explicit address never falls back"
        );
    }

    // The declined-packet pin lives on the HTTP door, not here
    // (stations_http.rs,
    // a_tree_pull_passes_over_a_declined_packet_and_records_it): review
    // 4e473be1 B1 measured that this module's private selector seam
    // changes signature under held car b44c0e94, so a pin on it broke
    // the assembled tree while both cars' own gates stayed green.

    #[test]
    fn tree_selection_skips_steps_the_executor_cannot_dispatch() {
        let mut wrongly_selected = Vec::new();
        for reason in [
            "another-holder",
            "active",
            "role",
            "model-class",
            "no-agent-block",
            "legacy-model",
            "own-review",
        ] {
            let (root, mut job, mut step, mut inputs, mut executor) = tree_fixture();
            match reason {
                "another-holder" => step.assignee_id = Some("agent-other".into()),
                // Somebody's already, even the caller's: the claim would 409.
                "active" => {
                    step.status = StepStatus::Active;
                    step.assignee_id = Some(executor.ids[0].clone());
                }
                "role" => step.metadata["authority_role"] = serde_json::json!("another-role"),
                "model-class" => executor.model_class = Some("another-class".into()),
                "no-agent-block" => step.metadata = serde_json::json!({}),
                "legacy-model" => inputs.protocols[0].steps[0].executor = None,
                "own-review" => {
                    job.kind = "ship-a-change".into();
                    job.metadata["built_by"] = serde_json::json!(executor.ids[0]);
                    inputs.protocols[0].kind = job.kind.clone();
                    inputs.protocols[0].steps[0].title = "review".into();
                    step.spec_slug = Some("review".into());
                    step.metadata["agent_profile"] = serde_json::json!("reviewer");
                }
                _ => unreachable!(),
            }
            let selected = head_in_tree(
                &root,
                &JobScope::All,
                &BTreeMap::new(),
                &[(job, vec![step])],
                &inputs,
                &executor,
                at(),
            )
            .expect("ineligible work is not an unreadable queue");
            if selected.is_some() {
                wrongly_selected.push(reason);
            }
        }
        assert!(
            wrongly_selected.is_empty(),
            "tree pull selected ineligible work: {wrongly_selected:?}"
        );
    }

    #[test]
    fn pull_reads_the_holder_and_role_before_judging_the_pinned_model() {
        let (_, job, mut step, inputs, mut executor) = tree_fixture();
        executor.ids.push("caller@example.test".into());
        let protocol = &inputs.protocols[0];
        let holders = [
            (None, true, false),
            (Some("agent-test"), true, true),
            (Some("caller@example.test"), true, true),
            (Some("agent-peer"), false, false),
            (Some(""), false, false),
        ];
        let roles = [
            (None, true),
            (Some(serde_json::Value::Null), true),
            (Some(serde_json::json!("")), true),
            (Some(serde_json::json!(" ")), false),
            (Some(serde_json::json!("engineering-agent")), true),
            (Some(serde_json::json!("finance")), false),
        ];
        for (assignee, eligible_holder, caller_holds) in holders {
            step.assignee_id = assignee.map(str::to_owned);
            for (role, eligible_role) in &roles {
                let fields = step.metadata.as_object_mut().unwrap();
                let _ = match role {
                    Some(role) => fields.insert("authority_role".into(), role.clone()),
                    None => fields.remove("authority_role"),
                };
                let expected = eligible_holder && (caller_holds || *eligible_role);
                for (model_class, model_eligible) in [("sol", true), ("opus", false)] {
                    executor.model_class = Some(model_class.to_owned());
                    assert_eq!(
                        executor.takes(&job, &step, Some(protocol)),
                        expected && model_eligible,
                        "assignee {assignee:?}, authority {role:?}, class {model_class}",
                    );
                }
            }
        }
    }

    /// The pinned CLASS decides, not the model the block launches on
    /// (backlog e1eaf72b): `model:opus|sol` admits a robot of either
    /// class, and a version declaring no kind keeps the launch-model
    /// comparison it was admitted under, which no person fails.
    #[test]
    fn pull_judges_each_model_class_by_the_pinned_set_or_the_legacy_model() {
        let (_, job, mut step, mut inputs, mut robot) = tree_fixture();
        step.metadata["agent_model"] = serde_json::json!("opus-5-5");
        let person = PullExecutor {
            ids: vec!["emp-tester".into()],
            ..Default::default()
        };
        for (declared, opus, sol, human) in [
            (Some("model:opus|sol"), true, true, false),
            (Some("model:opus"), true, false, false),
            (None, true, false, true),
        ] {
            inputs.protocols[0].steps[0].executor = declared.map(str::to_owned);
            let protocol = &inputs.protocols[0];
            for (class, model, expected) in
                [("opus", "opus-5-5", opus), ("sol", "gpt-6.1-sol", sol)]
            {
                robot.model_class = Some(class.into());
                robot.model = Some(model.into());
                assert_eq!(
                    robot.takes(&job, &step, Some(protocol)),
                    expected,
                    "{declared:?} pulled by class {class}",
                );
            }
            assert_eq!(
                person.takes(&job, &step, Some(protocol)),
                human,
                "{declared:?} pulled by a person",
            );
        }
    }

    #[test]
    fn a_person_can_pull_a_legacy_agent_block_without_a_model_of_their_own() {
        let (_, job, step, mut inputs, _) = tree_fixture();
        inputs.protocols[0].steps[0].executor = None;
        let person = PullExecutor {
            ids: vec!["emp-tester".into()],
            ..Default::default()
        };
        assert!(person.takes(&job, &step, Some(&inputs.protocols[0])));
    }

    #[test]
    fn a_released_legacy_step_needs_its_agent_block_on_each_tree_pull() {
        let (root, job, mut step, inputs, executor) = tree_fixture();
        let settings = crate::agent_spec::projected(&step.metadata).unwrap();
        step.metadata = serde_json::json!({});
        let mut active = inputs.protocols[0].clone();
        active.version += 1;
        active.steps[0].agent = Some(settings.clone());
        let mut workflows = BTreeMap::from([(job.kind.clone(), active)]);
        let packets = [(job.clone(), vec![step.clone()])];
        let select = |workflows: &BTreeMap<String, WorkflowSpec>| {
            head_in_tree(
                &root,
                &JobScope::All,
                workflows,
                &packets,
                &inputs,
                &executor,
                at(),
            )
            .unwrap()
            .map(|(_, step)| step.id)
        };
        assert_eq!(select(&workflows), Some(step.id));

        // A claim handed back leaves the same unassigned ready step.
        // The active row changed after that first selection.
        let next = workflows.get_mut(&job.kind).unwrap();
        next.version += 1;
        next.steps[0].agent = None;
        assert_eq!(select(&workflows), None);

        let next = workflows.get_mut(&job.kind).unwrap();
        next.version += 1;
        next.steps[0].agent = Some(settings);
        assert_eq!(select(&workflows), Some(step.id));
    }

    /// A BLOCKED PACKET IS NOT PULLED (backlog e6416efa). `boss block X
    /// --on Y[:step]` records `waiting_on` on X, and urgent-first passed
    /// over it, but the native pull behind `boss dispatch --next` did
    /// not read the edge: measured 2026-11-28 02:55Z, 9 open items stood
    /// blocked with a READY unheld `build`, 8 of them urgent, so a pull
    /// seat would have taken a blocked urgent build at the head of its
    /// station. Both selectors skip it, a whole-packet block and a
    /// step-level one alike, and an urgent blocked packet does not head
    /// the station over standard work that can run. A cleared block (the
    /// wake's `""`) is ready work again — the re-offer IS the clear.
    #[test]
    fn a_blocked_packet_is_passed_over_by_both_pulls_until_its_block_clears() {
        const BLOCKER: &str = "b13b8de9-0000-4000-8000-000000000001";
        let (root, job, step, inputs, executor) = tree_fixture();
        let (station, flat_job, flat_step) = fixture();
        let blocked = |job: &Job, metadata: Value| {
            let mut job = job.clone();
            job.id = boss_core::job::JobId::new();
            job.priority = boss_core::job::Priority::Urgent;
            job.metadata = metadata;
            job
        };
        let again = |step: &Step, job: &Job| {
            let mut step = step.clone();
            step.id = boss_core::job::StepId::new();
            step.job_id = job.id;
            step
        };
        for (said, metadata, pulled) in [
            (
                "a whole-packet block",
                crate::block::block_patch(BLOCKER, None, "after it closes", "a", "t"),
                false,
            ),
            (
                "a step-level block",
                crate::block::block_patch(BLOCKER, Some("merged"), "after it lands", "a", "t"),
                false,
            ),
            (
                "a hand-written edge",
                serde_json::json!({ "waiting_on": BLOCKER }),
                false,
            ),
            (
                "a cleared block",
                serde_json::json!({ "waiting_on": "" }),
                true,
            ),
        ] {
            let tree_waiter = blocked(&job, metadata.clone());
            let tree_step = again(&step, &tree_waiter);
            let tree = head_in_tree(
                &root,
                &JobScope::All,
                &BTreeMap::new(),
                &[
                    (job.clone(), vec![step.clone()]),
                    (tree_waiter.clone(), vec![tree_step]),
                ],
                &inputs,
                &executor,
                chrono::DateTime::<chrono::Utc>::UNIX_EPOCH,
            )
            .expect("a blocked packet is not an unreadable queue")
            .map(|(job, _)| job.id);
            let flat_waiter = blocked(&flat_job, metadata);
            let flat_waiter_step = again(&flat_step, &flat_waiter);
            let flat = head(
                &station,
                &JobScope::All,
                &BTreeMap::new(),
                &[
                    (flat_job.clone(), vec![flat_step.clone()]),
                    (flat_waiter.clone(), vec![flat_waiter_step]),
                ],
                chrono::DateTime::<chrono::Utc>::UNIX_EPOCH,
            )
            .expect("a blocked packet is not an unreadable queue")
            .map(|(job, _)| job.id);
            let (tree_want, flat_want) = if pulled {
                (tree_waiter.id, flat_waiter.id)
            } else {
                (job.id, flat_job.id)
            };
            assert_eq!(tree, Some(tree_want), "tree pull, {said}");
            assert_eq!(flat, Some(flat_want), "station pull, {said}");
        }
    }

    #[test]
    fn both_native_pulls_withhold_a_recorded_backlog_deferral() {
        use boss_core::job::Priority;
        use serde_json::json;

        let now = chrono::DateTime::<chrono::Utc>::UNIX_EPOCH;
        let (root, tree_later, tree_step, mut inputs, executor) = tree_fixture();
        let (station, flat_later, flat_step) = fixture();
        for (kind, priority, later_heads) in [
            ("backlog-item", Priority::Standard, true),
            ("backlog-item", Priority::Urgent, false),
            ("backlog-item", Priority::Emergency, false),
            ("fixture", Priority::Standard, false),
        ] {
            inputs.protocols[0].kind = kind.into();
            let packets = |mut later: Job, mut later_step: Step| {
                later.kind = kind.into();
                later.opened_on = now.date_naive().succ_opt().unwrap();
                let mut first = later.clone();
                first.id = boss_core::job::JobId::new();
                first.opened_on = now.date_naive();
                first.priority = priority;
                first.metadata = json!({
                    "waiting_until": {
                        "until": "a deployment prerequisite is ready",
                        "why": "The owner deferred this work",
                        "decided_by": "emp-owner", "by": "emp-owner",
                        "at": "1969-12-31T00:00:00Z"
                    },
                });
                let mut first_step = later_step.clone();
                first_step.id = boss_core::job::StepId::new();
                first_step.job_id = first.id;
                later_step.job_id = later.id;
                let expected = if later_heads { later.id } else { first.id };
                (
                    [(later, vec![later_step]), (first, vec![first_step])],
                    expected,
                )
            };
            let (tree_packets, tree_expected) = packets(tree_later.clone(), tree_step.clone());
            let (flat_packets, flat_expected) = packets(flat_later.clone(), flat_step.clone());
            let tree = head_in_tree(
                &root,
                &JobScope::All,
                &BTreeMap::new(),
                &tree_packets,
                &inputs,
                &executor,
                now,
            )
            .unwrap()
            .map(|(job, _)| job.id);
            let flat = head(
                &station,
                &JobScope::All,
                &BTreeMap::new(),
                &flat_packets,
                now,
            )
            .unwrap()
            .map(|(job, _)| job.id);
            assert_eq!(tree, Some(tree_expected), "tree pull, {kind} {priority:?}");
            assert_eq!(flat, Some(flat_expected), "flat pull, {kind} {priority:?}");
        }
    }

    /// A STEP ITS PULL'S DOOR REFUSED IS PASSED OVER BY BOTH PULLS
    /// (backlog 68d70af5); the adapters' revalidation calls the same two
    /// selectors. The urgent refused step would head either station;
    /// inside its window the standard work behind it does, and a refusal
    /// as old as the window heads again.
    #[test]
    fn a_pull_refused_step_is_passed_over_by_both_pulls_until_its_window_ends() {
        let (root, job, step, inputs, executor) = tree_fixture();
        let (station, flat_job, flat_step) = fixture();
        let now = at();
        let refused = |job: &Job, step: &Step, ago: chrono::TimeDelta| {
            let mut job = job.clone();
            job.id = boss_core::job::JobId::new();
            job.priority = boss_core::job::Priority::Urgent;
            let mut step = step.clone();
            step.id = boss_core::job::StepId::new();
            step.job_id = job.id;
            step.metadata[crate::step_release::KEY] = serde_json::json!({
                "why": "refused after the pull's claim", "by": "agent-test",
                "at": (now - ago).to_rfc3339(), "from": "agent-test",
                crate::step_release::PULL_REFUSED: true,
            });
            (job, vec![step])
        };
        let window = chrono::TimeDelta::hours(crate::step_release::PASS_OVER_HOURS);
        for (said, ago, pulled) in [
            ("refused a minute ago", chrono::TimeDelta::minutes(1), false),
            ("refused as the window ends", window, true),
        ] {
            let tree_refused = refused(&job, &step, ago);
            let tree_packets = [(job.clone(), vec![step.clone()]), tree_refused.clone()];
            let tree = head_in_tree(
                &root,
                &JobScope::All,
                &BTreeMap::new(),
                &tree_packets,
                &inputs,
                &executor,
                now,
            )
            .expect("a refused step is not an unreadable queue")
            .map(|(job, _)| job.id);
            let flat_refused = refused(&flat_job, &flat_step, ago);
            let flat = head(
                &station,
                &JobScope::All,
                &BTreeMap::new(),
                &[
                    (flat_job.clone(), vec![flat_step.clone()]),
                    flat_refused.clone(),
                ],
                now,
            )
            .expect("a refused step is not an unreadable queue")
            .map(|(job, _)| job.id);
            let (tree_want, flat_want) = if pulled {
                (tree_refused.0.id, flat_refused.0.id)
            } else {
                (job.id, flat_job.id)
            };
            assert_eq!(tree, Some(tree_want), "tree pull, {said}");
            assert_eq!(flat, Some(flat_want), "station pull, {said}");
        }
    }

    /// A CAR ABOARD A TRAIN IS PASSED OVER BY BOTH PULLS (backlog
    /// 5ea4b485). Car 5c8007d3's review stood ready for the 40 minutes
    /// train 8703d1b9 carried it (2026-12-14), and the review door then
    /// refused it as already collected. Here the car's review is HELD, so
    /// it would head either pull; aboard a train it heads neither, and
    /// once the train leaves it behind (its stamp cleared) it heads both
    /// again.
    #[test]
    fn a_car_aboard_a_train_is_passed_over_by_both_pulls_until_it_is_left_behind() {
        use crate::car::REVIEW_SLUG;

        let (root, next, next_step, mut inputs, executor) = tree_fixture();
        let mut car = Job::new(
            crate::regions::CAR_KIND,
            boss_core::job::Subject::new("custom", "fixture-car"),
            "Urgent car",
            "emp-owner",
            boss_core::job::Priority::Urgent,
            next.opened_on,
        );
        car.status = JobStatus::Open;
        let mut protocol = inputs.protocols[0].clone();
        protocol.kind = car.kind.clone();
        protocol.steps[0].title = REVIEW_SLUG.into();
        inputs.protocols.push(protocol);

        let mut review = Step::new(car.id, "task", "Review", 0);
        review.spec_slug = Some(REVIEW_SLUG.into());
        review.status = StepStatus::Ready;
        review.metadata = next_step.metadata.clone();
        review.metadata["agent_profile"] = serde_json::json!("reviewer");
        review.metadata["hold"] = serde_json::json!("trust boundary");
        review.metadata[crate::station_tree::AT_KEY] = serde_json::json!(root.id);

        for (train, selects_review) in [
            (
                serde_json::json!("8703d1b9-4ee1-4b09-9c17-6235b709fc4e"),
                false,
            ),
            (serde_json::Value::Null, true),
        ] {
            car.metadata = serde_json::json!({ "branch": "fix/a", "train": train });
            let population = [
                (car.clone(), vec![review.clone()]),
                (next.clone(), vec![next_step.clone()]),
            ];
            let tree = head_in_tree(
                &root,
                &JobScope::All,
                &BTreeMap::new(),
                &population,
                &inputs,
                &executor,
                at(),
            )
            .unwrap()
            .map(|(_, step)| step.id);
            let flat = head(&root, &JobScope::All, &BTreeMap::new(), &population, at())
                .unwrap()
                .map(|(_, step)| step.id);
            // The flat pull reads only the root's own addresses, where the
            // car's review is the one step: passed over, nothing heads it.
            let (tree_want, flat_want) = if selects_review {
                (Some(review.id), Some(review.id))
            } else {
                (Some(next_step.id), None)
            };
            assert_eq!(tree, tree_want, "tree pull, train {train}");
            assert_eq!(flat, flat_want, "station pull, train {train}");
        }
    }

    #[test]
    fn a_native_tree_pull_leaves_unheld_reviews_for_boarding() {
        use crate::car::{HOLD_SHA, LANDED_REVIEW_SLUG, REVIEW_SLUG};

        let (root, next, next_step, mut inputs, executor) = tree_fixture();
        let mut car = Job::new(
            crate::regions::CAR_KIND,
            boss_core::job::Subject::new("custom", "fixture-car"),
            "Urgent car",
            "emp-owner",
            boss_core::job::Priority::Urgent,
            next.opened_on,
        );
        car.status = JobStatus::Open;
        let mut protocol = inputs.protocols[0].clone();
        protocol.kind = car.kind.clone();
        protocol.steps[0].title = REVIEW_SLUG.into();
        let mut landed = protocol.steps[0].clone();
        landed.title = LANDED_REVIEW_SLUG.into();
        protocol.steps.push(landed);
        inputs.protocols.push(protocol);

        let mut review = Step::new(car.id, "task", "Review", 0);
        review.status = StepStatus::Ready;
        review.metadata = next_step.metadata.clone();
        review.metadata["agent_profile"] = serde_json::json!("reviewer");
        review.metadata[crate::station_tree::AT_KEY] = serde_json::json!(root.id);

        for (slug, hold, selects_review) in [
            (REVIEW_SLUG, serde_json::Value::Null, false),
            (REVIEW_SLUG, serde_json::json!(false), false),
            (REVIEW_SLUG, serde_json::json!("  "), false),
            (REVIEW_SLUG, serde_json::json!("trust boundary"), true),
            (LANDED_REVIEW_SLUG, serde_json::Value::Null, true),
        ] {
            review.spec_slug = Some(slug.into());
            review.metadata["hold"] = hold.clone();
            // Old head/release evidence can remain when the live hold is lifted.
            review.metadata[HOLD_SHA] = serde_json::json!("previous-head");
            review.metadata[crate::car::RELEASE] = serde_json::json!({});
            let population = [
                (car.clone(), vec![review.clone()]),
                (next.clone(), vec![next_step.clone()]),
            ];
            let selected = head_in_tree(
                &root,
                &JobScope::All,
                &BTreeMap::new(),
                &population,
                &inputs,
                &executor,
                at(),
            )
            .unwrap()
            .map(|(_, step)| step.id);
            let expected = if selects_review {
                review.id
            } else {
                next_step.id
            };
            assert_eq!(selected, Some(expected), "{slug}, hold {hold}");
            // The owner taking a step at the dock still sees the unheld car.
            let ordinary = head(&root, &JobScope::All, &BTreeMap::new(), &population, at())
                .unwrap()
                .map(|(_, step)| step.id);
            assert_eq!(ordinary, Some(review.id), "{slug}, hold {hold}");
        }

        review.spec_slug = Some(REVIEW_SLUG.into());
        review.metadata["hold"] = serde_json::json!(false);
        let context = SelectionContext {
            native_authority: None,
            actor_observation: None,
            prepared_policy: None,
            definition_fence: None,
            request_id: uuid::Uuid::new_v4(),
            station: root.clone(),
            scope: JobScope::All,
            active_workflows: BTreeMap::new(),
            tree_selection: Some(TreeSelection {
                inputs: inputs.clone(),
                executor,
            }),
            validated_job: next.clone(),
            validated_step: next_step.clone(),
        };
        let mut population = [(car.clone(), vec![review.clone()]), (next, vec![next_step])];
        assert!(context.revalidate(&population, at()).is_ok());
        population[0].1[0].metadata["hold"] = serde_json::json!("a hold arrived");
        assert!(
            context.revalidate(&population, at()).is_err(),
            "a newly held review changes the head"
        );

        let person = PullExecutor {
            ids: vec!["emp-reviewer".into()],
            roles: vec!["engineering-agent".into()],
            ..Default::default()
        };
        inputs.protocols[1].steps[0].executor = Some("role:engineering-agent".into());
        let selected = head_in_tree(
            &root,
            &JobScope::All,
            &BTreeMap::new(),
            &[(car, vec![review.clone()])],
            &inputs,
            &person,
            at(),
        )
        .unwrap()
        .map(|(_, step)| step.id);
        assert_eq!(selected, Some(review.id), "existing human tree selection");
    }
}

#[cfg(test)]
mod counter_scope_tests {
    use super::*;

    #[test]
    fn a_builder_feed_read_is_population_evidence_beyond_the_head() {
        let mut reading = serde_json::json!({"open_packets": 1, "competing": 1});
        assert!(!has_population_evidence_beyond_head(&reading));

        reading["urgent_builder_feed"] = serde_json::json!({});
        assert!(has_population_evidence_beyond_head(&reading));
    }

    fn receipt(path: &str, owner: Option<&str>) -> SelectionReceipt {
        let job = serde_json::json!({"owner_id":"claimant","subject":{"subject_kind":"custom","id":"selected"}});
        let mut row = serde_json::json!({"id":"private-run","kind":"agent-run","status":"open","agent":"claimant"});
        if let Some(owner) = owner {
            row["owner_id"] = serde_json::json!(owner);
            row["subject"] = serde_json::json!({"subject_kind":"custom","id":"counted"});
        }
        let mut copied = serde_json::json!({"version":1,"open_population":[[job.clone(),[]]]});
        copied[path] = if path == "run_population" {
            serde_json::json!({"rows":[row]})
        } else {
            serde_json::json!({"runs":[row]})
        };
        let hash = crate::selection_serialization::canonical_hash(&copied, None).unwrap();
        SelectionReceipt::from_value(serde_json::json!({"version":2,"validated":{"job":job},
            "owner_consumption":copied,"owner_consumption_hash":hash}))
        .unwrap()
    }
    /// The bounded evidence is held to the reader's scope exactly as the
    /// full copy was: a replay may not show a competitor the reader cannot
    /// read (f999363f).
    #[test]
    fn a_competing_packet_outside_current_read_scope_refuses_the_replay() {
        let selected = serde_json::json!({"owner_id":"claimant","subject":{"subject_kind":"custom","id":"selected"}});
        let rival = serde_json::json!({"owner_id":"private-owner","subject":{"subject_kind":"custom","id":"rival"}});
        let copied = serde_json::json!({"version":1,
            "competing_population":[[selected.clone(),[]],[rival,[]]],
            "population_read":{"open_packets":9,"competing":2}});
        let hash = crate::selection_serialization::canonical_hash(&copied, None).unwrap();
        let original = SelectionReceipt::from_value(serde_json::json!({"version":2,
            "validated":{"job":selected},"owner_consumption":copied,"owner_consumption_hash":hash}))
        .unwrap();
        assert!(original.require_read_scope(&JobScope::All).is_ok());
        assert!(
            original
                .require_read_scope(&JobScope::OwnerIs("claimant".into()))
                .is_err(),
            "a competitor outside the reader's scope must refuse the replay"
        );
    }

    /// A receipt from a8e91ac5 on keeps the head packet whole and counts
    /// the rest; every counted competitor passed `admitted_by` when it
    /// was read. A replay is admitted only by a scope that admits every
    /// binding `admitted_by` admits — or, when the head was the only
    /// competitor, by the head's own copied binding. Shaped as a receipt
    /// is written since 16a9f940, with no sha256; the stored shapes that
    /// carry one are pinned below.
    fn digested(count: u64, admitted_by: JobScope, skipped: u64) -> SelectionReceipt {
        let mut read = serde_json::json!({"open_packets":9,"competing":count});
        if skipped > 0 {
            read["skipped_unavailable_pin"] = skipped.into();
        }
        digested_reading(count, admitted_by, read)
    }

    fn digested_reading(count: u64, admitted_by: JobScope, read: Value) -> SelectionReceipt {
        let selected = serde_json::json!({"owner_id":"claimant","subject":{"subject_kind":"custom","id":"selected"}});
        let copied = serde_json::json!({"version":1,
            "competing_head":[selected.clone(),[]],
            "competitor_digest":{"count":count,"admitted_by":admitted_by,"of":COMPETITOR_DIGEST_OF},
            "population_read":read});
        let hash = crate::selection_serialization::canonical_hash(&copied, None).unwrap();
        SelectionReceipt::from_value(serde_json::json!({"version":2,
            "validated":{"job":selected},"owner_consumption":copied,"owner_consumption_hash":hash}))
        .unwrap()
    }

    /// A receipt naming the urgent step that withheld standard work names
    /// a packet beyond its head, so it replays only to a scope covering
    /// the one that packet was read under (review 4467fdcf F3).
    #[test]
    fn a_named_withholding_replays_only_inside_a_scope_covering_its_admission() {
        let claimant = || JobScope::OwnerIs("claimant".into());
        let read = serde_json::json!({"open_packets":9,"competing":1,
            "withheld_for_urgent":{"withheld":1,"job_id":"j","step_id":"s","step":"build"}});
        let receipt = digested_reading(1, JobScope::All, read.clone());
        assert!(receipt.require_read_scope(&JobScope::All).is_ok());
        assert!(receipt.require_read_scope(&claimant()).is_err());
        assert!(
            digested_reading(1, claimant(), read)
                .require_read_scope(&claimant())
                .is_ok()
        );
    }

    #[test]
    fn a_digested_competitor_set_replays_only_inside_a_scope_covering_its_admission() {
        let claimant = || JobScope::OwnerIs("claimant".into());
        let wider = JobScope::OwnerIn(vec!["claimant".into(), "peer".into()]);
        for (count, admitted_by, current, admitted) in [
            (1101, JobScope::All, JobScope::All, true),
            // Competitors admitted by All may belong to anyone: a narrower
            // reader cannot be shown they competed.
            (1101, JobScope::All, claimant(), false),
            (1101, claimant(), claimant(), true),
            (1101, claimant(), wider.clone(), true),
            (1101, wider.clone(), claimant(), false),
            (
                1101,
                JobScope::AccountIn(vec!["a".into()]),
                claimant(),
                false,
            ),
            // Only the head competed, and its own binding is checked.
            (1, JobScope::All, claimant(), true),
            (1, JobScope::All, JobScope::OwnerIs("other".into()), false),
        ] {
            let receipt = digested(count, admitted_by.clone(), 0);
            assert_eq!(
                receipt.require_read_scope(&current).is_ok(),
                admitted,
                "{count} competitors admitted by {admitted_by:?}, replayed under {current:?}"
            );
        }
    }

    #[test]
    fn tree_pull_skip_evidence_respects_the_original_scope() {
        let claimant = JobScope::OwnerIs("claimant".into());
        let receipt = digested(1, JobScope::All, 1);
        assert!(receipt.require_read_scope(&JobScope::All).is_ok());
        assert!(receipt.require_read_scope(&claimant).is_err());
        assert!(
            digested(1, claimant.clone(), 1)
                .require_read_scope(&claimant)
                .is_ok()
        );
    }

    /// The unversioned content-hash definition, carried by receipts
    /// written between a8e91ac5 and a710eec5.
    const CONTENT_HASH_DIGEST_OF: &str = "sha256 of the canonical JSON of [[job id, step id, revision], ...] in queue order, head first; a revision is the sha256 of the canonical JSON of [job, claimed step] exactly as the selection read them";
    /// The v2 row-version definition, carried by receipts written between
    /// a710eec5 and 16a9f940.
    const ROW_VERSION_DIGEST_OF: &str = "v2: sha256 of the canonical JSON of [[job id, step id, job row version, step row version], ...] in queue order, head first; a row version is the store's own write version of that row, read in the same statement as the row (PostgreSQL: xmin; in-memory: a write counter), moved by every write and by no read";

    /// A stored receipt that carries a `competitor_digest.sha256` under
    /// the definition `of`: it validates against its own hash, replays
    /// under the read-scope rule that reads only `count` and
    /// `admitted_by`, and is served as stored, never rewritten.
    fn a_stored_sha256_digest_receipt_still_verifies(of: &str) {
        let selected = serde_json::json!({"owner_id":"claimant","subject":{"subject_kind":"custom","id":"selected"}});
        let copied = serde_json::json!({"version":1,
            "competing_head":[selected.clone(),[]],
            "competitor_digest":{"count":1101,"sha256":"1".repeat(64),"admitted_by":JobScope::OwnerIs("claimant".into()),"of":of},
            "population_read":{"open_packets":1101,"competing":1101}});
        let hash = crate::selection_serialization::canonical_hash(&copied, None).unwrap();
        let exact = serde_json::to_string(&serde_json::json!({"version":2,
            "validated":{"job":selected},"owner_consumption":copied,"owner_consumption_hash":hash}))
        .unwrap();
        let original = SelectionReceipt::from_json(exact.clone()).unwrap();
        assert!(
            original
                .require_read_scope(&JobScope::OwnerIs("claimant".into()))
                .is_ok(),
            "{of}"
        );
        assert!(
            original
                .require_read_scope(&JobScope::OwnerIs("other".into()))
                .is_err(),
            "{of}"
        );
        assert_eq!(original.json(), exact, "served as stored, never rewritten");
    }

    /// A receipt keeps the definition it was written under. One written
    /// between a8e91ac5 and a710eec5 carries the unversioned content-hash
    /// text; it still validates against its own hash and replays under
    /// the same read-scope rule.
    #[test]
    fn a_historical_content_hash_digest_receipt_still_verifies() {
        a_stored_sha256_digest_receipt_still_verifies(CONTENT_HASH_DIGEST_OF);
    }

    /// One written between a710eec5 and 16a9f940 carries a v2 sha256 over
    /// PostgreSQL `xmin` values that no one can recompute; retiring the
    /// field from new receipts leaves it readable and replayable as stored.
    #[test]
    fn a_stored_v2_row_version_digest_receipt_still_verifies() {
        a_stored_sha256_digest_receipt_still_verifies(ROW_VERSION_DIGEST_OF);
    }

    /// The current definition is told apart from every stored one by its
    /// version, and names no digest: since 16a9f940 a receipt counts its
    /// competitors and records their admission, and hashes nothing.
    #[test]
    fn the_current_competitor_definition_is_v3_and_names_no_digest() {
        assert!(COMPETITOR_DIGEST_OF.starts_with("v3: "));
        for stored in [CONTENT_HASH_DIGEST_OF, ROW_VERSION_DIGEST_OF] {
            assert_ne!(COMPETITOR_DIGEST_OF, stored);
        }
        assert!(
            !COMPETITOR_DIGEST_OF.contains("sha256"),
            "{COMPETITOR_DIGEST_OF}"
        );
    }

    #[test]
    fn original_counter_rows_require_current_read_scope_in_both_native_shapes() {
        for path in ["run_population", "concurrency"] {
            let original = receipt(path, Some("private-owner"));
            assert!(original.require_read_scope(&JobScope::All).is_ok());
            assert!(
                original
                    .require_read_scope(&JobScope::OwnerIs("claimant".into()))
                    .is_err()
            );
            assert!(original.require_read_scope(&JobScope::All).is_ok());
            let own = receipt(path, Some("claimant"));
            assert!(
                own.require_read_scope(&JobScope::OwnerIs("claimant".into()))
                    .is_ok()
            );
        }
    }
    #[test]
    fn historical_unbound_counter_rows_are_not_reinterpreted_as_current_private_jobs() {
        for path in ["run_population", "concurrency"] {
            let original = receipt(path, None);
            let exact = original.json().to_owned();
            assert!(original.require_read_scope(&JobScope::All).is_ok());
            assert!(
                original
                    .require_read_scope(&JobScope::OwnerIs("claimant".into()))
                    .is_err()
            );
            assert_eq!(original.json(), exact);
        }
    }
}
