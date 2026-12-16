//! Read an exact-source full-main gate cohort for design 9370a31d.
//! The reader carries references to verdict steps. Its pre-approval
//! evidence classifies the source gate at read time.

use std::collections::BTreeSet;

use boss_core::machine_token::Client;
use boss_policy_client::User;
use chrono::{DateTime, Utc};
use reqwest::StatusCode;
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::failure_facts::{self, EquipmentFaultKind};
use crate::{flake, full_gate_on_main as main_gate, gate_reservation};

/// One exact-source query to the jobs list, with kind=gate-run,
/// partition=real, full=true, offset=0 and this limit. The store lists
/// and counts in separate reads. A page boundary cannot prove a coherent
/// cohort, so a read that needs another page is unavailable evidence.
pub const COHORT_LIMIT: usize = 32;
const FAILURE_LIMIT: usize = 8;
const FAILURE_BYTES: usize = 192;
// Full rows carry original receipts. Cap bytes independently of row count,
// since even a single legacy row may be larger than an ordinary gate packet.
const LIST_BODY_LIMIT: usize = 4 * 1024 * 1024;

/// The ref and full source hash that the caller already measured.
#[derive(Debug, Clone, Serialize)]
pub struct SourceMainGate {
    source_ref: &'static str,
    source_sha: String,
}

impl SourceMainGate {
    pub fn new(source_ref: &str, source_sha: &str) -> Option<Self> {
        let source_ref = match source_ref {
            "origin/main" => "origin/main",
            "refs/remotes/origin/main" => "refs/remotes/origin/main",
            _ => return None,
        };
        (source_sha.len() == 40
            && source_sha
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
        .then(|| Self {
            source_ref,
            source_sha: source_sha.into(),
        })
    }

    /// The existing jobs list matches these string locators in storage.
    /// Resident submissions protect them as mirrors of their source row.
    pub fn metadata_filter(&self) -> Value {
        json!({"branch": main_gate::BRANCH, "sha": self.source_sha})
    }

    /// Query parameters for `GET /api/jobs`. Use the same parameters
    /// with the control SHA when qualifying an empty reply. The caller
    /// must use an identity authorized to read the entire gate cohort.
    pub fn list_query(&self) -> [(&'static str, String); 6] {
        [
            ("kind", "gate-run".into()),
            ("partition", "real".into()),
            ("full", "true".into()),
            ("offset", "0".into()),
            ("limit", COHORT_LIMIT.to_string()),
            ("metadata", self.metadata_filter().to_string()),
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceGateState {
    Missing,
    Pending,
    Green,
    Failed,
    InfrastructureRefused,
    Unreadable,
}

/// The source-gate part of the pre-approval decision in design 9370a31d.
/// A workflow still has to verify its other requirements and refresh
/// the observation at the approval and publication edges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceGateCheck {
    KnownFailure,
    Unavailable,
    NoKnownFailure,
}

#[derive(Debug, Serialize)]
pub struct SourceGateApprovalEvidence {
    pub source_gate_check: SourceGateCheck,
    source_gate: SourceGateObservation,
}

/// A separate successful read of a known packet, using the same list
/// door, identity, partition and filters with the control's exact SHA.
pub struct SameDoorControl<'a> {
    pub source: &'a SourceMainGate,
    pub page: &'a Value,
    pub known_gate: Uuid,
}

/// A list read that did not answer, with the door's own error text. The
/// observation keeps a bounded prefix of it (review 956e82cd N3).
#[derive(Debug, Clone)]
pub enum GateReadFailure {
    Denied(String),
    Unavailable(String),
}

#[derive(Debug, Serialize)]
pub struct SourceGateObservation {
    #[serde(flatten)]
    source: SourceMainGate,
    observed_at: DateTime<Utc>,
    state: SourceGateState,
    reason: &'static str,
    gate_run: Option<Uuid>,
    verdict_step: Option<Uuid>,
    /// SHA-256 of the literal receipt string on this completed step.
    receipt_sha256: Option<String>,
    recorded_verdict: Option<&'static str>,
    receipt_verdict: Option<&'static str>,
    executed_mode: Option<&'static str>,
    verified_head: Option<String>,
    named_failures: Vec<String>,
    failures_omitted: bool,
    /// The denied or unavailable read's error, at most 192 bytes.
    read_error: Option<String>,
    /// The same-door positive control an absence rests on.
    control_sha: Option<String>,
    control_gate: Option<Uuid>,
}

impl SourceGateObservation {
    fn empty(source: &SourceMainGate, observed_at: DateTime<Utc>) -> Self {
        Self {
            source: source.clone(),
            observed_at,
            state: SourceGateState::Unreadable,
            reason: "",
            gate_run: None,
            verdict_step: None,
            receipt_sha256: None,
            recorded_verdict: None,
            receipt_verdict: None,
            executed_mode: None,
            verified_head: None,
            named_failures: Vec::new(),
            failures_omitted: false,
            read_error: None,
            control_sha: None,
            control_gate: None,
        }
    }

    fn with_state(mut self, state: SourceGateState, reason: &'static str) -> Self {
        self.state = state;
        self.reason = reason;
        self
    }

    pub fn state(&self) -> SourceGateState {
        self.state
    }

    pub fn into_approval_evidence(self) -> SourceGateApprovalEvidence {
        let source_gate_check = match self.state {
            SourceGateState::Failed => SourceGateCheck::KnownFailure,
            SourceGateState::Unreadable => SourceGateCheck::Unavailable,
            SourceGateState::Green
            | SourceGateState::Missing
            | SourceGateState::Pending
            | SourceGateState::InfrastructureRefused => SourceGateCheck::NoKnownFailure,
        };
        SourceGateApprovalEvidence {
            source_gate_check,
            source_gate: self,
        }
    }
}

fn id(value: &Value) -> Option<Uuid> {
    let id = value.get("id")?.as_str()?.parse::<Uuid>().ok()?;
    (!id.is_nil()).then_some(id)
}

fn exact_page<'a>(source: &SourceMainGate, page: &'a Value) -> Result<&'a [Value], &'static str> {
    let rows = page["data"]
        .as_array()
        .ok_or("gate list has no data array")?;
    if page["full"].as_bool() != Some(true)
        || page["offset"].as_u64() != Some(0)
        || page["limit"].as_u64() != Some(COHORT_LIMIT as u64)
        || page["total"].as_u64() != Some(rows.len() as u64)
        || rows.len() > COHORT_LIMIT
    {
        return Err("the exact-source page does not account for the complete cohort");
    }
    let mut ids = BTreeSet::new();
    for row in rows {
        let metadata = gate_reservation::source_metadata(&row["metadata"])
            .map_err(|_| "a gate's source metadata is unreadable")?;
        if !id(row).is_some_and(|id| ids.insert(id))
            || row["kind"].as_str() != Some("gate-run")
            || row["partition"].as_str() != Some("real")
            || metadata["branch"].as_str() != Some(main_gate::BRANCH)
            || metadata["sha"].as_str() != Some(source.source_sha.as_str())
        {
            return Err("the exact-source page contains a foreign or duplicate packet");
        }
        if metadata
            .get(main_gate::MARK)
            .is_some_and(|mark| !mark.is_boolean())
        {
            return Err("a gate's main-gate marker is unreadable");
        }
    }
    Ok(rows)
}

fn control_passed(control: &SameDoorControl<'_>) -> bool {
    exact_page(control.source, control.page).is_ok_and(|rows| {
        rows.iter().any(|row| {
            id(row) == Some(control.known_gate) && main_gate::is_main_gate(&row["metadata"])
        })
    })
}

/// Collect read-only evidence through the caller's existing jobs client.
/// The caller supplies its configured jobs base and an authorized viewer.
/// Only a valid empty page triggers a control read, using that same client,
/// destination, viewer and query with a different, previously known SHA.
pub async fn read_source_gate(
    http: &Client,
    jobs_base: &str,
    viewer: &User,
    source: &SourceMainGate,
    known_control: Option<(&SourceMainGate, Uuid)>,
    observed_at: DateTime<Utc>,
) -> SourceGateObservation {
    let Ok(viewer) = serde_json::to_string(viewer) else {
        return observe_source_gate(
            source,
            Err(GateReadFailure::Unavailable(
                "gate viewer is unreadable".into(),
            )),
            None,
            observed_at,
        );
    };
    let url = format!("{}/api/jobs", jobs_base.trim_end_matches('/'));
    // Not through `read_source_gate_with`: a future holding its async
    // closure is not provably `Send`, and a dispatcher handler's must be.
    let read = |source: &SourceMainGate| {
        http.get(&url)
            .header("x-boss-user", &viewer)
            .query(&source.list_query())
            .send()
    };
    let page = match answered(read(source).await).await {
        Ok(page) => page,
        Err(failure) => return observe_source_gate(source, Err(failure), None, observed_at),
    };
    let control = match control_owed(source, known_control, &page) {
        Some((known, gate)) => Some((known, gate, answered(read(known).await).await)),
        None => None,
    };
    observe_controlled(source, &page, control, observed_at)
}

async fn answered(
    sent: Result<reqwest::Response, reqwest::Error>,
) -> Result<Value, GateReadFailure> {
    decode_gate_list_response(sent.map_err(transport_failure)?).await
}

/// Use a caller's guarded jobs transport for both the exact query and
/// any positive control. The supplied reader must use the same jobs
/// list door, viewer and filters for each requested source.
pub async fn read_source_gate_with(
    source: &SourceMainGate,
    known_control: Option<(&SourceMainGate, Uuid)>,
    observed_at: DateTime<Utc>,
    read: impl AsyncFn(&SourceMainGate) -> Result<Value, GateReadFailure>,
) -> SourceGateObservation {
    let page = match read(source).await {
        Ok(page) => page,
        Err(failure) => return observe_source_gate(source, Err(failure), None, observed_at),
    };
    let control = match control_owed(source, known_control, &page) {
        Some((known, gate)) => Some((known, gate, read(known).await)),
        None => None,
    };
    observe_controlled(source, &page, control, observed_at)
}

/// The positive control an exact-source page still owes: only a valid
/// empty one does, and only a different source can answer for it.
fn control_owed<'a>(
    source: &SourceMainGate,
    known_control: Option<(&'a SourceMainGate, Uuid)>,
    page: &Value,
) -> Option<(&'a SourceMainGate, Uuid)> {
    known_control.filter(|(known, _)| {
        known.source_sha != source.source_sha
            && page["data"].as_array().is_some_and(Vec::is_empty)
            && exact_page(source, page).is_ok()
    })
}

/// Observe a page beside the control read for it. A control that did not
/// answer is the failed read, never an absence.
fn observe_controlled(
    source: &SourceMainGate,
    page: &Value,
    control: Option<(&SourceMainGate, Uuid, Result<Value, GateReadFailure>)>,
    observed_at: DateTime<Utc>,
) -> SourceGateObservation {
    let control = match control {
        Some((known, gate, Ok(page))) => Some((known, gate, page)),
        Some((_, _, Err(mut failure))) => {
            let (GateReadFailure::Denied(detail) | GateReadFailure::Unavailable(detail)) =
                &mut failure;
            detail.insert_str(0, "same-door positive control: ");
            return observe_source_gate(source, Err(failure), None, observed_at);
        }
        None => None,
    };
    observe_source_gate(
        source,
        Ok(page),
        control
            .as_ref()
            .map(|(source, gate, page)| SameDoorControl {
                source,
                page,
                known_gate: *gate,
            }),
        observed_at,
    )
}

fn transport_failure(error: reqwest::Error) -> GateReadFailure {
    GateReadFailure::Unavailable(error.without_url().to_string())
}

/// Decode a full jobs-list response within the source gate reader's
/// byte bound. An HTTP error never becomes an empty gate cohort.
pub async fn decode_gate_list_response(
    mut response: reqwest::Response,
) -> Result<Value, GateReadFailure> {
    let status = response.status();
    match status {
        StatusCode::OK => {}
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            return Err(GateReadFailure::Denied(format!("HTTP {status}")));
        }
        _ => return Err(GateReadFailure::Unavailable(format!("HTTP {status}"))),
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport_failure)? {
        if bytes.len() + chunk.len() > LIST_BODY_LIMIT {
            return Err(GateReadFailure::Unavailable(
                "gate list response exceeds byte bound".into(),
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes)
        .map_err(|_| GateReadFailure::Unavailable("gate list response is not JSON".into()))
}

/// Observe a complete exact-source cohort. A positive control is required
/// when the list is empty. Opening time comes from the persisted packet
/// column. Equal times on the newest qualifying attempts are ambiguous.
/// The newest attempt decides, except that a recorded red stands until a
/// newer attempt judges the tree green or red.
pub fn observe_source_gate(
    source: &SourceMainGate,
    page: Result<&Value, GateReadFailure>,
    control: Option<SameDoorControl<'_>>,
    observed_at: DateTime<Utc>,
) -> SourceGateObservation {
    use SourceGateState::{Failed, Green, Missing, Unreadable};
    let empty = || SourceGateObservation::empty(source, observed_at);
    let failed_read = |reason, error: &str| {
        let mut observation = empty().with_state(Unreadable, reason);
        observation.read_error = Some(bounded(error));
        observation
    };
    let rows = match page {
        Ok(page) => match exact_page(source, page) {
            Ok(rows) => rows,
            Err(reason) => return empty().with_state(Unreadable, reason),
        },
        Err(GateReadFailure::Denied(error)) => return failed_read("gate read denied", &error),
        Err(GateReadFailure::Unavailable(error)) => {
            return failed_read("gate read unavailable", &error);
        }
    };
    let control = control
        .filter(control_passed)
        .map(|control| (control.source.source_sha.clone(), control.known_gate));
    if rows.is_empty() && control.is_none() {
        return empty().with_state(
            Unreadable,
            "empty gate read has no same-door positive control",
        );
    }

    let mut attempts = Vec::new();
    for row in rows
        .iter()
        .filter(|row| main_gate::is_main_gate(&row["metadata"]))
    {
        let Some(observation) = classify(row, empty()) else {
            continue;
        };
        let Some(opened_at) = row["opened_at"]
            .as_str()
            .and_then(|text| text.parse::<DateTime<Utc>>().ok())
            .filter(|opened_at| *opened_at <= observed_at)
        else {
            return observation.with_state(Unreadable, "gate admission time is unreadable");
        };
        attempts.push((opened_at, observation));
    }
    attempts.sort_unstable_by_key(|(opened_at, _)| std::cmp::Reverse(*opened_at));
    let tied = |at: usize| {
        attempts
            .get(at + 1)
            .is_some_and(|(next, _)| *next == attempts[at].0)
    };
    if attempts.is_empty() {
        return with_control(
            empty().with_state(Missing, "no qualifying full main gate for this source"),
            control,
        );
    }
    if tied(0) {
        return empty().with_state(Unreadable, "newest gate attempts share an admission time");
    }
    // A recorded red is superseded only by a newer JUDGED verdict. A newer
    // pending, refused, lost, withdrawn or unreadable attempt judged no
    // tree, so it cannot hide a known failed gate on this source. The
    // conductor launches no main gate on a sha already judged red
    // (full_gate_on_main.rs), but Q1's hard stop must not depend on that
    // rule (review 956e82cd N2).
    let judged = |state| matches!(state, Green | Failed);
    if !judged(attempts[0].1.state)
        && let Some(at) = attempts.iter().position(|(_, o)| judged(o.state))
        && attempts[at].1.state == Failed
    {
        if tied(at) {
            return empty().with_state(Unreadable, "judged gate attempts share an admission time");
        }
        return attempts.swap_remove(at).1.with_state(
            Failed,
            "full main gate recorded branch failures; no newer attempt judged the tree",
        );
    }
    attempts.swap_remove(0).1
}

/// Name the same-door control that made an absence trustworthy, so the
/// record shown at a signature says which read it rests on (review
/// 956e82cd N3).
fn with_control(
    mut observation: SourceGateObservation,
    control: Option<ControlRef>,
) -> SourceGateObservation {
    if let Some(control) = control {
        observation.control_sha = Some(control.0);
        observation.control_gate = Some(control.1);
    }
    observation
}

/// A positive control's exact sha and the known gate it found.
type ControlRef = (String, Uuid);

fn bounded(text: &str) -> String {
    text[..text.floor_char_boundary(FAILURE_BYTES)].to_owned()
}

fn verdict_word(word: &str) -> Option<&'static str> {
    match word {
        "green" => Some("green"),
        "failed" => Some("failed"),
        "lost" => Some("lost"),
        "refused" => Some("refused"),
        "withdrawn" => Some("withdrawn"),
        "unreadable" => Some("unreadable"),
        _ => None,
    }
}

fn classify(row: &Value, mut observation: SourceGateObservation) -> Option<SourceGateObservation> {
    use SourceGateState::{Failed, Green, InfrastructureRefused, Pending, Unreadable};
    observation.gate_run = id(row);
    let Some(step) = flake::verdict_step(row).filter(|step| id(step).is_some()) else {
        return Some(observation.with_state(Unreadable, "gate verdict step is unreadable"));
    };
    observation.verdict_step = id(step);
    let open = match row["status"].as_str() {
        Some("open") => true,
        Some("closed") => false,
        _ => return Some(observation.with_state(Unreadable, "gate packet status is unreadable")),
    };
    // Only a verdict not yet recorded is pending. A completed verdict step
    // is read for its verdict whatever the packet's status: the packet
    // closes in a separate dispatcher act after the verdict lands (the
    // outcome steps of infra/platform/workflows/gate-run.toml read
    // steps.record-verdict.metadata.verdict; on gate-run 3a625365 the gap
    // was 177 ms, and nothing bounds it), so a recorded red on an open
    // packet is a red (review 956e82cd B1).
    if step["status"].as_str() != Some("completed") {
        return Some(
            if open
                && matches!(
                    step["status"].as_str(),
                    Some("ready" | "active" | "pending")
                )
            {
                observation.with_state(Pending, "gate verdict is not yet recorded")
            } else {
                observation.with_state(Unreadable, "gate has no completed verdict step")
            },
        );
    }

    if let Some(raw) = flake::raw_receipt(row) {
        observation.receipt_sha256 = Some(boss_core::evidence::sha256_hex(raw.as_bytes()));
    }
    let recorded = flake::verdict(row).and_then(verdict_word);
    observation.recorded_verdict = recorded;
    let receipt = flake::receipt(row);
    observation.receipt_verdict = receipt
        .as_ref()
        .and_then(|value| value["verdict"].as_str().and_then(verdict_word));
    let expected_outcome = match recorded {
        Some("green") => Some("completed"),
        recorded => recorded,
    };
    if let Some(outcome) = row.pointer("/metadata/outcome")
        && (expected_outcome.is_none() || outcome.as_str() != expected_outcome)
    {
        return Some(
            observation.with_state(Unreadable, "gate outcome contradicts the recorded verdict"),
        );
    }
    // A lost gate can leave prose instead of JSON. A refusal can happen
    // before a checkout exists. These states carry no verified tree.
    let full = if let Some(receipt) = receipt.as_ref() {
        match qualification(receipt, &observation.source.source_sha) {
            Qualification::ForeignHead => {
                return Some(observation.with_state(Unreadable, "receipt head contradicts source"));
            }
            Qualification::NotFull => return None,
            Qualification::Full => {
                observation.executed_mode = Some("full");
                observation.verified_head = Some(observation.source.source_sha.clone());
                true
            }
            Qualification::Unverified => false,
        }
    } else {
        false
    };
    let (state, reason) = match (recorded, observation.receipt_verdict, full) {
        (Some("green"), Some("green"), true)
            if clean_checks(receipt.as_ref()?)
                && failure_facts::recorded(&step["metadata"]).is_none() =>
        {
            (Green, "full main gate passed")
        }
        (Some("failed"), Some("failed"), true) => {
            let receipt = receipt.as_ref()?;
            // The facts the recorder wrote at verdict time govern, as
            // failure_facts::recorded says every reader must. Recompute
            // only a step recorded before car T3a, which carries none: a
            // signature table widened since (724007d3) must not re-judge
            // an immutable record (review 956e82cd N1).
            let facts = failure_facts::recorded(&step["metadata"])
                .unwrap_or_else(|| failure_facts::failure_facts("failed", Some(receipt)));
            if facts.product_defect.is_some() {
                summarize_failures(&mut observation, receipt);
                (Failed, "full main gate recorded branch failures")
            } else if facts
                .equipment_fault
                .is_some_and(|fault| fault.kind == EquipmentFaultKind::StallDeadline)
            {
                (InfrastructureRefused, "gate recorded a machine fault")
            } else {
                (
                    Unreadable,
                    "failed gate did not record a readable branch verdict",
                )
            }
        }
        (Some("failed" | "refused"), Some("refused"), _) => (
            InfrastructureRefused,
            "gate refused before judging the tree",
        ),
        (Some("lost"), None | Some("lost"), _) => (
            InfrastructureRefused,
            "gate environment ended without a verdict",
        ),
        (Some("withdrawn"), None | Some("withdrawn"), _) => (
            InfrastructureRefused,
            "gate withdrawn before judging the tree",
        ),
        _ => (
            Unreadable,
            "gate receipt and recorded verdict do not establish an executed full main gate",
        ),
    };
    // A green is a pass only once its packet has closed on it.
    if open && state == Green {
        return Some(observation.with_state(
            Unreadable,
            "green verdict recorded but the gate packet is not closed",
        ));
    }
    Some(observation.with_state(state, reason))
}

enum Qualification {
    Full,
    NotFull,
    ForeignHead,
    Unverified,
}

fn qualification(receipt: &Value, source_sha: &str) -> Qualification {
    let head = receipt["head"].as_str();
    if head.is_some_and(|head| !matches!(head, "" | "unknown") && head != source_sha)
        || receipt
            .pointer("/recorded_by/head_matches_launch")
            .and_then(Value::as_bool)
            == Some(false)
        || receipt
            .pointer("/recorded_by/launched_sha")
            .and_then(Value::as_str)
            .is_some_and(|launched| launched != source_sha)
    {
        return Qualification::ForeignHead;
    }
    let mode = receipt["mode"].as_str();
    let scope = receipt["scope"].as_str();
    let dirty = receipt["dirty"].as_bool();
    let data_only = receipt["data_only"].as_bool();
    if matches!(mode, Some("auto" | "scoped" | "lints" | "quick"))
        || scope.is_some_and(|scope| !scope.is_empty())
        || dirty == Some(true)
        || data_only == Some(true)
    {
        return Qualification::NotFull;
    }
    if mode == Some("full")
        && head == Some(source_sha)
        && scope == Some("")
        && dirty == Some(false)
        && data_only == Some(false)
    {
        Qualification::Full
    } else {
        Qualification::Unverified
    }
}

fn clean_checks(receipt: &Value) -> bool {
    receipt["checks"].as_array().is_some_and(|checks| {
        !checks.is_empty()
            && checks.iter().all(|check| {
                check["name"].as_str().is_some_and(|name| !name.is_empty())
                    && check["result"].as_str() == Some("pass")
            })
    }) && receipt
        .get("fails")
        .is_none_or(|fails| fails.as_array().is_some_and(Vec::is_empty))
}

fn summarize_failures(observation: &mut SourceGateObservation, receipt: &Value) {
    let checks = flake::failing_checks(receipt).unwrap_or_default();
    let entries = receipt["fails"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str);
    for failure in entries.chain(checks.iter().map(String::as_str)) {
        // Keep the named test, not the panic or traceback. The complete
        // original remains on the completed verdict step and in its log.
        let name = failure.split(" - ").next().unwrap_or_default();
        if observation.named_failures.len() == FAILURE_LIMIT {
            observation.failures_omitted = true;
            break;
        }
        if name.len() > FAILURE_BYTES {
            observation.failures_omitted = true;
        }
        let name = &name[..name.floor_char_boundary(FAILURE_BYTES)];
        if !name.is_empty() && !observation.named_failures.iter().any(|prior| prior == name) {
            observation.named_failures.push(name.to_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const HEAD: &str = "1d371be53b8cccb1a001d07b8b376dadfcb6a1c9";
    const GATE: &str = "3a625365-ac4b-44d1-ae97-0185b2e2e55b";
    const VERDICT_STEP: &str = "a8f67895-5207-4527-afb9-20251d24ba5c";
    const NEWER: &str = "bae6c0cc-ff96-42b6-bcee-bec0d4102a59";
    const OTHER_HEAD: &str = "dddddddddddddddddddddddddddddddddddddddd";

    // Reduce the recorded incident to the fields the reader needs. The
    // packet had no top-level mode and the failing test is in receipt.fails.
    fn historical_run() -> Value {
        json!({
            "id": GATE, "kind": "gate-run", "status": "closed",
            "partition": "real",
            "opened_at": "2026-11-19T04:11:21.299434Z",
            "metadata": {"branch": "main", "sha": HEAD, "main_gate": true, "outcome": "failed"},
            "steps": [{
                "id": VERDICT_STEP, "spec_slug": "record-verdict", "status": "completed",
                "metadata": {"verdict": "failed", "receipt": json!({
                    "head": HEAD, "mode": "full", "scope": "", "data_only": false, "dirty": false,
                    "verdict": "failed", "checks": [{"name": "test", "result": "fail"}],
                    "fails": ["test: routing_tests::a_readings_template_keeps_its_literal_suffix_in_the_route_probe - panicked at crates/core/boss-gateway/src/main.rs:1681:9: the interpolated sensor identity must retain the readings door"]
                }).to_string()}
            }]
        })
    }

    fn source() -> SourceMainGate {
        SourceMainGate::new("origin/main", HEAD).unwrap()
    }

    fn page(rows: Vec<Value>) -> Value {
        json!({"full": true, "offset": 0, "limit": COHORT_LIMIT, "total": rows.len(), "data": rows})
    }

    fn observe(rows: Vec<Value>) -> SourceGateObservation {
        observe_source_gate(&source(), Ok(&page(rows)), None, observed_at())
    }

    fn observed_at() -> DateTime<Utc> {
        "2026-11-19T15:00:00Z".parse().unwrap()
    }

    fn set_receipt(record: &mut Value, modify: impl FnOnce(&mut Value)) {
        let slot = &mut record["steps"][0]["metadata"]["receipt"];
        let mut receipt: Value = serde_json::from_str(slot.as_str().unwrap()).unwrap();
        modify(&mut receipt);
        *slot = json!(receipt.to_string());
    }

    fn green_run() -> Value {
        let mut run = historical_run();
        run["metadata"]["outcome"] = json!("completed");
        run["steps"][0]["metadata"]["verdict"] = json!("green");
        set_receipt(&mut run, |receipt| {
            receipt["verdict"] = json!("green");
            receipt["checks"][0]["result"] = json!("pass");
            receipt["fails"] = json!([]);
        });
        run
    }

    #[test]
    fn publish_source_gate_observes_the_historical_red() {
        let run = historical_run();
        let expected_digest =
            boss_core::evidence::sha256_hex(flake::raw_receipt(&run).unwrap().as_bytes());
        let observation = observe(vec![run]);
        assert_eq!(observation.state(), SourceGateState::Failed);
        assert_eq!(observation.source.source_sha, HEAD);
        assert_eq!(observation.verified_head.as_deref(), Some(HEAD));
        assert_eq!(observation.executed_mode, Some("full"));
        assert_eq!(observation.gate_run.unwrap().to_string(), GATE);
        assert_eq!(observation.verdict_step.unwrap().to_string(), VERDICT_STEP);
        assert_eq!(observation.receipt_sha256, Some(expected_digest));
        assert_eq!(
            observation.named_failures[0],
            "test: routing_tests::a_readings_template_keeps_its_literal_suffix_in_the_route_probe"
        );
    }

    #[test]
    fn a_foreign_head_or_contradictory_green_cannot_pass() {
        let green = green_run();
        assert_eq!(observe(vec![green.clone()]).state(), SourceGateState::Green);
        let mut foreign = green.clone();
        foreign["metadata"]["sha"] = json!(OTHER_HEAD);
        assert_eq!(observe(vec![foreign]).state(), SourceGateState::Unreadable);
        let mut foreign = green.clone();
        set_receipt(&mut foreign, |receipt| receipt["head"] = json!(OTHER_HEAD));
        assert_eq!(observe(vec![foreign]).state(), SourceGateState::Unreadable);
        let mut contradictory = green.clone();
        set_receipt(&mut contradictory, |receipt| {
            receipt["verdict"] = json!("failed")
        });
        assert_eq!(
            observe(vec![contradictory]).state(),
            SourceGateState::Unreadable
        );
        let mut contradictory = green.clone();
        contradictory["metadata"]["outcome"] = json!("failed");
        assert_eq!(
            observe(vec![contradictory]).state(),
            SourceGateState::Unreadable
        );
        let mut contradictory = green;
        set_receipt(&mut contradictory, |receipt| {
            receipt["checks"][0]["result"] = json!("fail")
        });
        assert_eq!(
            observe(vec![contradictory]).state(),
            SourceGateState::Unreadable
        );
    }

    #[test]
    fn scoped_dirty_auto_and_data_only_attempts_are_ineligible() {
        for (key, value) in [
            ("mode", json!("scoped")),
            ("scope", json!("boss-jobs")),
            ("mode", json!("auto")),
            ("dirty", json!(true)),
            ("data_only", json!(true)),
        ] {
            let mut run = green_run();
            set_receipt(&mut run, |receipt| receipt[key] = value);
            assert_eq!(
                observe(vec![run]).state(),
                SourceGateState::Missing,
                "{key}"
            );
        }
        let mut candidate = green_run();
        candidate["metadata"]["main_gate"] = json!(false);
        assert_eq!(observe(vec![candidate]).state(), SourceGateState::Missing);
    }

    #[test]
    fn newer_pending_gate_masks_older_green_and_a_tied_time_is_unreadable() {
        let green = green_run();
        let mut pending = green.clone();
        pending["id"] = json!(NEWER);
        pending["status"] = json!("open");
        pending["metadata"]
            .as_object_mut()
            .unwrap()
            .remove("outcome");
        pending["steps"][0]["status"] = json!("ready");
        pending["steps"][0]["metadata"] = json!({});
        assert_eq!(
            observe(vec![green.clone(), pending.clone()]).state(),
            SourceGateState::Unreadable
        );
        pending["opened_at"] = json!("2026-11-19T09:12:00+05:00");
        let observation = observe(vec![green, pending]);
        assert_eq!(observation.state(), SourceGateState::Pending);
        assert_eq!(observation.gate_run.unwrap().to_string(), NEWER);
        assert_eq!(observation.verified_head, None);
    }

    // Review 956e82cd B1. The packet closes in a separate dispatcher act
    // after record-verdict completes (gate-run 3a625365: verdict 04:52:58.328Z,
    // outcome 04:52:58.505Z), so a recorded red on an open packet is a red.
    #[test]
    fn a_completed_red_on_a_still_open_packet_is_failed_not_pending() {
        let mut run = historical_run();
        run["status"] = json!("open");
        run["metadata"].as_object_mut().unwrap().remove("outcome");
        let observation = observe(vec![run]);
        assert_eq!(observation.state(), SourceGateState::Failed);
        assert_eq!(observation.recorded_verdict, Some("failed"));
        assert!(observation.receipt_sha256.is_some());
        assert_eq!(
            observation.named_failures[0],
            "test: routing_tests::a_readings_template_keeps_its_literal_suffix_in_the_route_probe"
        );
        // A green recorded before its packet closed is not yet a pass.
        let mut green = green_run();
        green["status"] = json!("open");
        green["metadata"].as_object_mut().unwrap().remove("outcome");
        assert_eq!(observe(vec![green]).state(), SourceGateState::Unreadable);
    }

    // Review 956e82cd N1. The facts the recorder wrote at verdict time
    // decide; today's signature table must not re-judge an old record.
    #[test]
    fn the_recorded_failure_facts_govern_a_red() {
        let mut stalled = historical_run();
        stalled["steps"][0]["metadata"]["equipment_fault"] = json!({
            "kind": "stall-deadline", "checks": ["test"],
            "io_full_s": 200, "wall_s": 300, "why": "test stalled on io.full"
        });
        assert_eq!(
            observe(vec![stalled]).state(),
            SourceGateState::InfrastructureRefused
        );
        let mut unjudged = historical_run();
        unjudged["steps"][0]["metadata"]["equipment_fault"] = json!({
            "kind": "unjudged", "checks": [], "io_full_s": null, "wall_s": null,
            "why": "nothing judged"
        });
        assert_eq!(observe(vec![unjudged]).state(), SourceGateState::Unreadable);
        let mut defect = historical_run();
        defect["steps"][0]["metadata"]["product_defect"] =
            json!({"checks": ["test"], "entries": 1, "why": "assertion"});
        assert_eq!(observe(vec![defect]).state(), SourceGateState::Failed);
    }

    // Review 956e82cd N2. Only a newer judged verdict supersedes a red.
    #[test]
    fn a_newer_attempt_that_judged_nothing_keeps_an_older_red() {
        let newer = |modify: &dyn Fn(&mut Value)| {
            let mut run = historical_run();
            run["id"] = json!(NEWER);
            run["opened_at"] = json!("2026-11-19T05:00:00Z");
            modify(&mut run);
            run
        };
        let pending = newer(&|run| {
            run["status"] = json!("open");
            run["metadata"].as_object_mut().unwrap().remove("outcome");
            run["steps"][0]["status"] = json!("ready");
            run["steps"][0]["metadata"] = json!({});
        });
        let refused = newer(&|run| {
            run["steps"][0]["metadata"]["receipt"] =
                json!(r#"{"verdict":"refused","refused_because":"disk floor"}"#);
        });
        for later in [pending, refused] {
            let observation = observe(vec![historical_run(), later]);
            assert_eq!(observation.state(), SourceGateState::Failed);
            assert_eq!(observation.gate_run.unwrap().to_string(), GATE);
        }
        let mut green = green_run();
        green["id"] = json!(NEWER);
        green["opened_at"] = json!("2026-11-19T05:00:00Z");
        let observation = observe(vec![historical_run(), green]);
        assert_eq!(observation.state(), SourceGateState::Green);
        assert_eq!(observation.gate_run.unwrap().to_string(), NEWER);
    }

    #[test]
    fn absent_incomplete_and_denied_reads_keep_distinct_evidence() {
        let historical = page(vec![historical_run()]);
        let empty = page(vec![]);
        let source = source();
        let control = || {
            Some(SameDoorControl {
                source: &source,
                page: &historical,
                known_gate: GATE.parse().unwrap(),
            })
        };
        let missing = SourceMainGate::new("origin/main", OTHER_HEAD).unwrap();
        let absent = observe_source_gate(&missing, Ok(&empty), control(), observed_at());
        assert_eq!(absent.state(), SourceGateState::Missing);
        // The absence names the control it rests on (review 956e82cd N3).
        assert_eq!(absent.control_sha.as_deref(), Some(HEAD));
        assert_eq!(absent.control_gate.unwrap().to_string(), GATE);
        assert_eq!(
            observe_source_gate(&missing, Ok(&empty), None, observed_at()).state(),
            SourceGateState::Unreadable
        );
        // The same successful control cannot turn a denied read into absence.
        let error = format!("403 Forbidden: {}", "x".repeat(400));
        let denied = observe_source_gate(
            &missing,
            Err(GateReadFailure::Denied(error.clone())),
            control(),
            observed_at(),
        );
        assert_eq!(denied.state(), SourceGateState::Unreadable);
        assert_eq!(denied.reason, "gate read denied");
        assert_eq!(denied.read_error.as_deref(), Some(&error[..FAILURE_BYTES]));
        assert_eq!(denied.control_sha, None);
        for broken_page in [
            json!({"full": true, "offset": 0, "limit": COHORT_LIMIT, "total": 33, "data": [historical_run()]}),
            json!({"full": true, "offset": 32, "limit": COHORT_LIMIT, "total": 1, "data": [historical_run()]}),
            json!({"full": true, "offset": 0, "limit": COHORT_LIMIT, "data": []}),
            page(vec![historical_run(), historical_run()]),
        ] {
            assert_eq!(
                observe_source_gate(&source, Ok(&broken_page), control(), observed_at()).state(),
                SourceGateState::Unreadable
            );
        }
        assert_eq!(
            source.metadata_filter(),
            json!({"branch": "main", "sha": HEAD})
        );
        assert!(SourceMainGate::new("mirror/main", HEAD).is_none());
        assert!(SourceMainGate::new("origin/main", &HEAD[..12]).is_none());
    }

    #[test]
    fn legacy_refusal_and_unreadable_receipt_are_different() {
        let mut refused = historical_run();
        refused["steps"][0]["metadata"]["receipt"] =
            json!(r#"{"verdict":"refused","refused_because":"disk floor"}"#);
        let observation = observe(vec![refused]);
        assert_eq!(observation.state(), SourceGateState::InfrastructureRefused);
        assert_eq!(observation.recorded_verdict, Some("failed"));
        assert_eq!(observation.receipt_verdict, Some("refused"));
        assert_eq!(observation.verified_head, None);
        assert!(observation.receipt_sha256.is_some());

        let mut unreadable = historical_run();
        unreadable["steps"][0]["metadata"]["receipt"] = json!("carrier cut the receipt");
        let observation = observe(vec![unreadable]);
        assert_eq!(observation.state(), SourceGateState::Unreadable);
        assert!(observation.receipt_sha256.is_some());
    }

    #[test]
    fn large_failure_text_leaves_only_a_bounded_summary_and_exact_reference() {
        let mut run = historical_run();
        set_receipt(&mut run, |receipt| {
            receipt["fails"] = json!(
                (0..32)
                    .map(|i| format!("test: {i}{} - panic details", "é".repeat(1024)))
                    .collect::<Vec<_>>()
            );
        });
        let raw = flake::raw_receipt(&run).unwrap();
        assert!(raw.len() > 60_000);
        let digest = boss_core::evidence::sha256_hex(raw.as_bytes());
        let observation = observe(vec![run]);
        assert_eq!(observation.state(), SourceGateState::Failed);
        assert_eq!(observation.receipt_sha256, Some(digest));
        assert_eq!(observation.named_failures.len(), FAILURE_LIMIT);
        assert!(observation.failures_omitted);
        let bounded = serde_json::to_string(&observation).unwrap();
        assert!(bounded.len() < 2500);
        assert!(!bounded.contains("panic details"));
    }
}
