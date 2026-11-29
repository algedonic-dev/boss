//! Inert scheduler-demand accounting; no observation, publication or admission.
//!
//! CPU/memory requests are scheduler demand, never measured usage. The supported
//! fixed-request profile follows Kubernetes 1.36.2, commit
//! 24e2b02af5543d7910c2bb074c7264df5a8f0467, component-helpers/resource/helpers.go.
//! Pod-level resources, DRA additions and unequal resize state are unavailable.
//! This kernel authenticates nothing: a future adapter must verify the observer,
//! classifier registry and native binding evidence before publishing any record.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use num_bigint::BigUint;
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

pub mod capture;
pub mod pending;
pub mod pod_inventory;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Resources {
    #[serde(serialize_with = "units")]
    pub millicores: u64,
    #[serde(serialize_with = "units")]
    pub bytes: u64,
}

fn units<S: serde::Serializer>(value: &u64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&value.to_string())
}

impl Resources {
    /// Conservative capacity ingestion for a future read adapter. Fractional
    /// scheduler units are unavailable capacity, never rounded-up permission.
    /// This parses supplied facts only; it does not authenticate a Node read.
    pub fn from_allocatable_quantities(cpu: &str, memory: &str) -> Result<Self, Unavailable> {
        Self {
            millicores: u64::try_from(quantity(cpu)? / 1_000_000)
                .map_err(|_| Unavailable::Overflow)?,
            bytes: u64::try_from(quantity(memory)? / 1_000_000_000)
                .map_err(|_| Unavailable::Overflow)?,
        }
        .scheduler_units()
    }
    pub fn from_quantities(cpu: &str, memory: &str) -> Result<Self, Unavailable> {
        Raw(quantity(cpu)?, quantity(memory)?).rounded()
    }
    /// Kubernetes Value/MilliValue are signed 64-bit scheduler units. Preserve
    /// generic u64 liability arithmetic, but refuse scheduler range loss here;
    /// quantity.go at the pinned commit caps BinarySI instead of preserving it.
    fn scheduler_units(self) -> Result<Self, Unavailable> {
        let max = i64::MAX.unsigned_abs();
        if self.millicores > max || self.bytes > max {
            return Err(Unavailable::Overflow);
        }
        Ok(self)
    }
    fn add(self, other: Self) -> Result<Self, Unavailable> {
        Ok(Self {
            millicores: self
                .millicores
                .checked_add(other.millicores)
                .ok_or(Unavailable::Overflow)?,
            bytes: self
                .bytes
                .checked_add(other.bytes)
                .ok_or(Unavailable::Overflow)?,
        })
    }
    fn max(self, other: Self) -> Self {
        Self {
            millicores: self.millicores.max(other.millicores),
            bytes: self.bytes.max(other.bytes),
        }
    }
    fn subtract(self, other: Self) -> Result<Self, Unavailable> {
        Ok(Self {
            millicores: self
                .millicores
                .checked_sub(other.millicores)
                .ok_or(Unavailable::Oversubscribed)?,
            bytes: self
                .bytes
                .checked_sub(other.bytes)
                .ok_or(Unavailable::Oversubscribed)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Unavailable {
    #[error("unsupported scheduler profile or resource semantics")]
    Unsupported,
    #[error("malformed resource observation")]
    Malformed,
    #[error("invalid or unsupported exact quantity")]
    Quantity,
    #[error("scheduler unit range or exact resource arithmetic overflow")]
    Overflow,
    #[error("observation bound exceeded; no partial total")]
    Bounds,
    #[error("observation identity or generation invalid or mismatched")]
    Identity,
    #[error("inventory incomplete, denied or missing provenance")]
    Incomplete,
    #[error("clock or observation validity unavailable")]
    Clock,
    #[error("explicit host or unrequested-work reserve unavailable")]
    ReserveUnknown,
    #[error("versioned workload classification unavailable")]
    Classification,
    #[error("native claim, Job or Pod binding incomplete or mismatched")]
    Binding,
    #[error("pod lifecycle unavailable")]
    Lifecycle,
    #[error("scheduler liabilities exceed allocatable resources")]
    Oversubscribed,
}

/// Exact nanounits until aggregation is over. Rounding each container first
/// would invent demand (two 100u CPU requests total 1m, not 2m).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Raw(u128, u128);
impl Raw {
    fn add(self, other: Self) -> Result<Self, Unavailable> {
        Ok(Self(
            self.0.checked_add(other.0).ok_or(Unavailable::Overflow)?,
            self.1.checked_add(other.1).ok_or(Unavailable::Overflow)?,
        ))
    }
    fn max(self, other: Self) -> Self {
        Self(self.0.max(other.0), self.1.max(other.1))
    }
    fn rounded(self) -> Result<Resources, Unavailable> {
        let ceil = |n: u128, divisor: u128| {
            u64::try_from(n / divisor + u128::from(!n.is_multiple_of(divisor)))
                .map_err(|_| Unavailable::Overflow)
        };
        Resources {
            millicores: ceil(self.0, 1_000_000)?,
            bytes: ceil(self.1, 1_000_000_000)?,
        }
        .scheduler_units()
    }
}

/// Bounded exact Kubernetes quantity grammar; unsupported sub-nano precision
/// refuses instead of silently rounding a fact at ingestion. No floating point.
fn quantity(text: &str) -> Result<u128, Unavailable> {
    if text.is_empty() || text.len() > 128 {
        return Err(Unavailable::Quantity);
    }
    let text = text.strip_prefix('+').unwrap_or(text);
    let end = text
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(text.len());
    let (number, suffix) = text.split_at(end);
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    if (whole.is_empty() && fraction.is_empty())
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(Unavailable::Quantity);
    }
    let coefficient = format!("{whole}{fraction}");
    let mut value =
        BigUint::parse_bytes(coefficient.as_bytes(), 10).ok_or(Unavailable::Quantity)?;
    let exponent: i32 = match suffix {
        "" => 0,
        "n" => -9,
        "u" => -6,
        "m" => -3,
        "k" => 3,
        "M" => 6,
        "G" => 9,
        "T" => 12,
        "P" => 15,
        "E" => 18,
        "Ki" | "Mi" | "Gi" | "Ti" | "Pi" | "Ei" => {
            let power = match suffix {
                "Ki" => 10,
                "Mi" => 20,
                "Gi" => 30,
                "Ti" => 40,
                "Pi" => 50,
                _ => 60,
            };
            value <<= power;
            0
        }
        s if s.starts_with(['e', 'E']) => s[1..].parse().map_err(|_| Unavailable::Quantity)?,
        _ => return Err(Unavailable::Quantity),
    };
    if !(-64..=64).contains(&exponent) {
        return Err(Unavailable::Quantity);
    }
    let shift = 9 + exponent - i32::try_from(fraction.len()).map_err(|_| Unavailable::Quantity)?;
    let factor = BigUint::from(10_u8).pow(shift.unsigned_abs());
    if shift < 0 {
        if &value % &factor != BigUint::default() {
            return Err(Unavailable::Quantity);
        }
        value /= factor;
    } else {
        value *= factor;
    }
    value.try_into().map_err(|_| Unavailable::Overflow)
}

fn map(value: Option<&Value>) -> Result<Option<&serde_json::Map<String, Value>>, Unavailable> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(m)) => Ok(Some(m)),
        _ => Err(Unavailable::Malformed),
    }
}
fn resources(value: Option<&Value>) -> Result<Raw, Unavailable> {
    let row = map(value)?;
    let get = |key| match row.and_then(|m| m.get(key)) {
        None => Ok(0),
        Some(Value::String(s)) => quantity(s),
        _ => Err(Unavailable::Quantity),
    };
    Ok(Raw(get("cpu")?, get("memory")?))
}
fn array(value: Option<&Value>) -> Result<&[Value], Unavailable> {
    match value {
        None | Some(Value::Null) => Ok(&[]),
        Some(Value::Array(a)) if a.len() <= crate::resource_occupancy::MAX_ROWS => Ok(a),
        _ => Err(Unavailable::Malformed),
    }
}
fn token(value: &str) -> Result<(), Unavailable> {
    if value.is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
        Err(Unavailable::Identity)
    } else {
        Ok(())
    }
}
fn name(value: &Value) -> Result<&str, Unavailable> {
    let n = value
        .get("name")
        .and_then(Value::as_str)
        .ok_or(Unavailable::Malformed)?;
    token(n)?;
    Ok(n)
}

fn demand(pod: &Value) -> Result<(Resources, bool), Unavailable> {
    crate::resource_occupancy::bounded(&[pod]).map_err(|_| Unavailable::Bounds)?;
    let spec = pod
        .get("spec")
        .and_then(Value::as_object)
        .ok_or(Unavailable::Malformed)?;
    if map(spec.get("resources"))?.is_some_and(|m| !m.is_empty())
        || !array(spec.get("resourceClaims"))?.is_empty()
    {
        return Err(Unavailable::Unsupported);
    }
    let status = map(pod.get("status"))?;
    if let Some(s) = status {
        if s.get("resize")
            .is_some_and(|v| !v.is_null() && v.as_str() != Some(""))
            || !array(s.get("nodeAllocatableResourceClaimStatuses"))?.is_empty()
        {
            return Err(Unavailable::Unsupported);
        }
        for c in array(s.get("conditions"))? {
            if c.get("type")
                .and_then(Value::as_str)
                .ok_or(Unavailable::Malformed)?
                .starts_with("PodResize")
            {
                return Err(Unavailable::Unsupported);
            }
        }
    }
    let mut statuses = BTreeMap::new();
    for key in ["containerStatuses", "initContainerStatuses"] {
        for s in array(status.and_then(|s| s.get(key)))? {
            if statuses.insert(name(s)?, s).is_some() {
                return Err(Unavailable::Malformed);
            }
        }
    }
    let regular = array(spec.get("containers"))?;
    if regular.is_empty() {
        return Err(Unavailable::Malformed);
    }
    let mut names = BTreeSet::new();
    let mut unrequested = false;
    let mut request = |container: &Value, init: bool| -> Result<Raw, Unavailable> {
        let n = name(container)?;
        if !names.insert(n.to_owned()) {
            return Err(Unavailable::Malformed);
        }
        if !init && container.get("restartPolicy").is_some_and(|v| !v.is_null()) {
            return Err(Unavailable::Unsupported);
        }
        let r = map(container.get("resources"))?;
        let req = resources(r.and_then(|r| r.get("requests")))?;
        unrequested |= req.0 == 0 || req.1 == 0;
        if let Some(s) = statuses.remove(n) {
            let sr = map(s.get("resources"))?;
            if sr.is_some() && resources(sr.and_then(|r| r.get("requests")))? != req {
                return Err(Unavailable::Unsupported);
            }
            if s.get("allocatedResources").is_some_and(|v| !v.is_null())
                && resources(s.get("allocatedResources"))? != req
            {
                return Err(Unavailable::Unsupported);
            }
        }
        Ok(req)
    };
    let mut total = Raw::default();
    for c in regular {
        total = total.add(request(c, false)?)?;
    }
    let mut sidecars = Raw::default();
    let mut init_peak = Raw::default();
    for c in array(spec.get("initContainers"))? {
        let r = request(c, true)?;
        let current = match c.get("restartPolicy") {
            None | Some(Value::Null) => sidecars.add(r)?,
            Some(Value::String(s)) if s == "Always" => {
                sidecars = sidecars.add(r)?;
                total = total.add(r)?;
                sidecars
            }
            _ => return Err(Unavailable::Unsupported),
        };
        init_peak = init_peak.max(current);
    }
    if !statuses.is_empty() {
        return Err(Unavailable::Unsupported);
    }
    // Pod-status aggregate resources are not used when spec.resources is absent
    // (upstream PodRequests). Container status equality above is still checked.
    Ok((
        total
            .max(init_peak)
            .add(resources(spec.get("overhead"))?)?
            .rounded()?,
        unrequested,
    ))
}

/// Pure fixed-request calculation, not a live-server compatibility or admission
/// assertion. Observation construction additionally requires a supported profile.
pub fn scheduler_requests(pod: &Value) -> Result<Resources, Unavailable> {
    demand(pod).map(|d| d.0)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SchedulerProfile {
    version: String,
    commit: String,
    emulation: String,
}
impl SchedulerProfile {
    pub fn for_server(version: &str, commit: &str, emulation: &str) -> Result<Self, Unavailable> {
        if version != "v1.36.2"
            || commit != "24e2b02af5543d7910c2bb074c7264df5a8f0467"
            || emulation != "1.36"
        {
            return Err(Unavailable::Unsupported);
        }
        Ok(Self {
            version: version.into(),
            commit: commit.into(),
            emulation: emulation.into(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RuleRef {
    id: Uuid,
    #[serde(serialize_with = "units")]
    version: u64,
}
impl RuleRef {
    pub fn new(id: Uuid, version: u64) -> Result<Self, Unavailable> {
        if id.is_nil() || version == 0 {
            return Err(Unavailable::Classification);
        }
        Ok(Self { id, version })
    }
}

/// Technical accounting partitions, not a platform workload taxonomy. A future
/// adapter must obtain the rule from the versioned registry, not a pod label.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Classification {
    Platform(RuleRef),
    Worker { rule: RuleRef, claim_id: Uuid },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PodFact {
    uid: Uuid,
    node_uid: Uuid,
    node_name: String,
    job_uid: Option<Uuid>,
    phase: String,
    terminating: bool,
    requests: Resources,
    unrequested: bool,
    classification: Option<Classification>,
}
impl PodFact {
    /// Accept a raw API pod, validate every relevant resource before lifecycle
    /// filtering, then retain only allowlisted fields. Raw environment/arguments,
    /// labels and secret references never enter the observation.
    pub fn from_api(
        _profile: &SchedulerProfile,
        pod: &Value,
        node_uid: Uuid,
        classification: Option<Classification>,
    ) -> Result<Self, Unavailable> {
        let (requests, unrequested) = demand(pod)?;
        let uid = pod
            .pointer("/metadata/uid")
            .and_then(Value::as_str)
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or(Unavailable::Identity)?;
        let node_name = pod
            .pointer("/spec/nodeName")
            .and_then(Value::as_str)
            .ok_or(Unavailable::Identity)?
            .to_owned();
        token(&node_name)?;
        if uid.is_nil() || node_uid.is_nil() {
            return Err(Unavailable::Identity);
        }
        let phase = pod
            .pointer("/status/phase")
            .and_then(Value::as_str)
            .ok_or(Unavailable::Lifecycle)?
            .to_owned();
        if !matches!(
            phase.as_str(),
            "Pending" | "Running" | "Succeeded" | "Failed"
        ) {
            return Err(Unavailable::Lifecycle);
        }
        let mut job_uid = None;
        let mut controller_uid = None;
        for owner in array(pod.pointer("/metadata/ownerReferences"))? {
            let kind = owner
                .get("kind")
                .and_then(Value::as_str)
                .ok_or(Unavailable::Identity)?;
            token(kind)?;
            let id = owner
                .get("uid")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok())
                .filter(|u| !u.is_nil())
                .ok_or(Unavailable::Identity)?;
            let controlling = match owner.get("controller") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(b)) => *b,
                _ => return Err(Unavailable::Identity),
            };
            if controlling {
                if controller_uid.replace(id).is_some() {
                    return Err(Unavailable::Identity);
                }
                if kind == "Job" {
                    job_uid = Some(id);
                }
            }
        }
        let terminating = match pod.pointer("/metadata/deletionTimestamp") {
            None | Some(Value::Null) => false,
            Some(Value::String(s)) => {
                DateTime::parse_from_rfc3339(s).map_err(|_| Unavailable::Malformed)?;
                true
            }
            _ => return Err(Unavailable::Malformed),
        };
        Ok(Self {
            uid,
            node_uid,
            node_name,
            job_uid,
            phase,
            terminating,
            requests,
            unrequested,
            classification,
        })
    }
}

/// Input provenance is a claim to be authenticated by a future read adapter.
/// Private Observation fields prevent bypassing its bounded constructor.
#[derive(Debug, Clone, Serialize)]
pub struct ListCut {
    pub resource_version: Option<String>,
    pub read_at: DateTime<Utc>,
    pub complete: bool,
    pub denied: bool,
    pub continuation: Option<String>,
}

/// Qualify one complete, unfiltered Kubernetes core/v1 NodeList for a host.
/// The caller must establish the source of the bytes and the read time. This
/// checks list completeness and node identity without authenticating the read
/// or joining it to a pod inventory.
pub fn qualify_node_inventory(
    raw: &[u8],
    expected_name: &str,
    expected_uid: Uuid,
    read_at: DateTime<Utc>,
) -> Result<(ListCut, Resources), Unavailable> {
    token(expected_name)?;
    if expected_uid.is_nil() {
        return Err(Unavailable::Identity);
    }
    if raw.len() > crate::resource_occupancy::MAX_BYTES {
        return Err(Unavailable::Bounds);
    }
    let list: Value = serde_json::from_slice(raw).map_err(|_| Unavailable::Malformed)?;
    if list.get("apiVersion").and_then(Value::as_str) != Some("v1")
        || list.get("kind").and_then(Value::as_str) != Some("NodeList")
    {
        return Err(Unavailable::Malformed);
    }
    let metadata = map(list.get("metadata"))?.ok_or(Unavailable::Incomplete)?;
    let resource_version = metadata
        .get("resourceVersion")
        .and_then(Value::as_str)
        .filter(|version| token(version).is_ok())
        .ok_or(Unavailable::Incomplete)?;
    if let Some(cursor) = metadata.get("continue")
        && !cursor.as_str().ok_or(Unavailable::Malformed)?.is_empty()
    {
        return Err(Unavailable::Incomplete);
    }
    if let Some(remaining) = metadata.get("remainingItemCount")
        && remaining.as_u64().ok_or(Unavailable::Malformed)? != 0
    {
        return Err(Unavailable::Incomplete);
    }
    let nodes = list
        .get("items")
        .and_then(Value::as_array)
        .ok_or(Unavailable::Malformed)?;
    crate::resource_occupancy::check_rows(nodes.len()).map_err(|_| Unavailable::Bounds)?;
    if nodes.is_empty() {
        return Err(Unavailable::Incomplete);
    }

    let mut names = BTreeSet::new();
    let mut uids = BTreeSet::new();
    let mut selected = None;
    for node in nodes {
        // Native NodeList items typically omit TypeMeta. Check it if present.
        if node
            .get("kind")
            .is_some_and(|kind| kind.as_str() != Some("Node"))
            || node
                .get("apiVersion")
                .is_some_and(|version| version.as_str() != Some("v1"))
        {
            return Err(Unavailable::Malformed);
        }
        let metadata = node.get("metadata").ok_or(Unavailable::Identity)?;
        let node_name = name(metadata).map_err(|_| Unavailable::Identity)?;
        let uid = metadata
            .get("uid")
            .and_then(Value::as_str)
            .and_then(|uid| Uuid::parse_str(uid).ok())
            .filter(|uid| !uid.is_nil())
            .ok_or(Unavailable::Identity)?;
        if !names.insert(node_name) || !uids.insert(uid) {
            return Err(Unavailable::Identity);
        }
        if node_name == expected_name {
            if uid != expected_uid {
                return Err(Unavailable::Identity);
            }
            if metadata
                .get("deletionTimestamp")
                .is_some_and(|v| !v.is_null())
            {
                return Err(Unavailable::Incomplete);
            }
            selected = Some(node);
        }
    }
    let node = selected.ok_or(Unavailable::Identity)?;
    let status = map(node.get("status"))?.ok_or(Unavailable::Incomplete)?;
    let allocatable = map(status.get("allocatable"))?.ok_or(Unavailable::Incomplete)?;
    let quantity = |key| {
        allocatable
            .get(key)
            .ok_or(Unavailable::Incomplete)?
            .as_str()
            .ok_or(Unavailable::Quantity)
    };
    let allocatable =
        Resources::from_allocatable_quantities(quantity("cpu")?, quantity("memory")?)?;
    Ok((
        ListCut {
            resource_version: Some(resource_version.to_owned()),
            read_at,
            complete: true,
            denied: false,
            continuation: None,
        },
        allocatable,
    ))
}
#[derive(Debug, Clone, Serialize)]
pub struct ClaimBinding {
    pub claim_id: Uuid,
    pub run_id: Uuid,
    pub job_uid: Uuid,
    pub pod_uid: Uuid,
    pub node_uid: Uuid,
    pub reserved: Resources,
}
/// The claim/native-binding inventory is an independent view. Its generation
/// is the enclosing observation's observer epoch (one canonical definition),
/// not an invented ordering of Kubernetes resourceVersions or claim IDs.
#[derive(Debug, Clone, Serialize)]
pub struct BindingCut {
    pub source: String,
    pub consistency: String,
    pub read_at: DateTime<Utc>,
    pub complete: bool,
    pub denied: bool,
    pub continuation: Option<String>,
}
#[derive(Debug, Clone, Serialize)]
pub struct ReserveEvidence {
    pub observation_id: Uuid,
    pub resources: Resources,
    pub covers_unrequested: bool,
}
#[derive(Debug, Clone, Serialize)]
pub struct ObservationInput {
    pub id: Uuid,
    pub cluster: String,
    pub node_uid: Uuid,
    pub node_name: String,
    pub observer: String,
    #[serde(serialize_with = "units")]
    pub generation: u64,
    pub profile: SchedulerProfile,
    pub read_started_at: DateTime<Utc>,
    pub observed_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub nodes: ListCut,
    pub pods: ListCut,
    pub declared: Option<Resources>,
    pub allocatable: Resources,
    pub host_reserve: Option<ReserveEvidence>,
    pub pod_facts: Vec<PodFact>,
    pub bindings: Vec<ClaimBinding>,
    pub bindings_cut: Option<BindingCut>,
}
#[derive(Debug, Clone, Serialize)]
pub struct Observation {
    input: ObservationInput,
}

/// Independently captured lists are never represented as an atomic snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Budget {
    pub observation_id: Uuid,
    pub consistency: &'static str,
    pub declared: Option<Resources>,
    pub allocatable: Resources,
    pub platform_requests: Resources,
    pub host_reserve: Resources,
    pub worker_liabilities: Resources,
    pub remainder: Resources,
}
#[derive(Debug, Clone)]
pub struct ExpectedObserver {
    pub cluster: String,
    pub node_uid: Uuid,
    pub observer: String,
    pub generation: u64,
}
#[derive(Debug, Clone, Copy)]
pub struct ClockWindow {
    earliest: DateTime<Utc>,
    latest: DateTime<Utc>,
}
impl ClockWindow {
    pub fn new(earliest: DateTime<Utc>, latest: DateTime<Utc>) -> Result<Self, Unavailable> {
        if earliest > latest {
            return Err(Unavailable::Clock);
        }
        Ok(Self { earliest, latest })
    }
}
impl Observation {
    pub fn new(mut input: ObservationInput) -> Result<Self, Unavailable> {
        input.allocatable.scheduler_units()?;
        crate::resource_occupancy::bounded(&[&input]).map_err(|_| Unavailable::Bounds)?;
        crate::resource_occupancy::check_rows(input.pod_facts.len())
            .map_err(|_| Unavailable::Bounds)?;
        crate::resource_occupancy::check_rows(input.bindings.len())
            .map_err(|_| Unavailable::Bounds)?;
        for s in [&input.cluster, &input.node_name, &input.observer] {
            token(s)?;
        }
        if input.id.is_nil() || input.node_uid.is_nil() || input.generation == 0 {
            return Err(Unavailable::Identity);
        }
        if input.read_started_at > input.observed_at || input.expires_at <= input.observed_at {
            return Err(Unavailable::Clock);
        }
        for cut in [&input.nodes, &input.pods] {
            if cut.read_at < input.read_started_at || cut.read_at > input.observed_at {
                return Err(Unavailable::Clock);
            }
            for s in [cut.resource_version.as_ref(), cut.continuation.as_ref()]
                .into_iter()
                .flatten()
            {
                if s.len() > 256 {
                    return Err(Unavailable::Bounds);
                }
            }
        }
        if let Some(cut) = &input.bindings_cut {
            if cut.read_at < input.read_started_at || cut.read_at > input.observed_at {
                return Err(Unavailable::Clock);
            }
            for s in [&cut.source, &cut.consistency] {
                if s.len() > 256 {
                    return Err(Unavailable::Bounds);
                }
            }
            if cut.continuation.as_ref().is_some_and(|s| s.len() > 256) {
                return Err(Unavailable::Bounds);
            }
        }
        if input
            .host_reserve
            .as_ref()
            .is_some_and(|r| r.observation_id.is_nil())
        {
            return Err(Unavailable::Identity);
        }
        let mut pods = BTreeSet::new();
        for p in &input.pod_facts {
            if p.node_uid != input.node_uid || p.node_name != input.node_name {
                return Err(Unavailable::Identity);
            }
            if !pods.insert(p.uid) {
                return Err(Unavailable::Binding);
            }
        }
        let (mut claims, mut runs, mut jobs, mut bound_pods) = (
            BTreeSet::new(),
            BTreeSet::new(),
            BTreeSet::new(),
            BTreeSet::new(),
        );
        for b in &input.bindings {
            if [b.claim_id, b.run_id, b.job_uid, b.pod_uid, b.node_uid]
                .iter()
                .any(Uuid::is_nil)
                || b.node_uid != input.node_uid
            {
                return Err(Unavailable::Identity);
            }
            if !claims.insert(b.claim_id)
                || !runs.insert(b.run_id)
                || !jobs.insert(b.job_uid)
                || !bound_pods.insert(b.pod_uid)
            {
                return Err(Unavailable::Binding);
            }
        }
        input.pod_facts.sort_by_key(|p| p.uid);
        input.bindings.sort_by_key(|b| b.claim_id);
        Ok(Self { input })
    }

    /// A remainder is a bounded scheduler accounting result, never permission to
    /// place work. Reservation/admission CAS and native lifecycle are separate.
    pub fn assess(
        &self,
        expected: &ExpectedObserver,
        clock: Option<ClockWindow>,
    ) -> Result<Budget, Unavailable> {
        let i = &self.input;
        if expected.cluster != i.cluster
            || expected.node_uid != i.node_uid
            || expected.observer != i.observer
            || expected.generation != i.generation
        {
            return Err(Unavailable::Identity);
        }
        let clock = clock.ok_or(Unavailable::Clock)?;
        if clock.earliest < i.observed_at || clock.latest >= i.expires_at {
            return Err(Unavailable::Clock);
        }
        for cut in [&i.nodes, &i.pods] {
            if !cut.complete
                || cut.denied
                || cut.continuation.as_ref().is_some_and(|s| !s.is_empty())
                || cut
                    .resource_version
                    .as_ref()
                    .is_none_or(|s| token(s).is_err())
            {
                return Err(Unavailable::Incomplete);
            }
        }
        let cut = i.bindings_cut.as_ref().ok_or(Unavailable::Incomplete)?;
        if !cut.complete
            || cut.denied
            || token(&cut.source).is_err()
            || token(&cut.consistency).is_err()
            || cut.continuation.as_ref().is_some_and(|s| !s.is_empty())
        {
            return Err(Unavailable::Incomplete);
        }
        let reserve = i.host_reserve.as_ref().ok_or(Unavailable::ReserveUnknown)?;
        let bindings: BTreeMap<_, _> = i.bindings.iter().map(|b| (b.claim_id, b)).collect();
        let mut used = BTreeSet::new();
        let mut platform = Resources::default();
        let mut workers = Resources::default();
        for p in &i.pod_facts {
            let class = p
                .classification
                .as_ref()
                .ok_or(Unavailable::Classification)?;
            let terminal = matches!(p.phase.as_str(), "Succeeded" | "Failed");
            if !terminal && p.unrequested && !reserve.covers_unrequested {
                return Err(Unavailable::ReserveUnknown);
            }
            match class {
                Classification::Platform(_) => {
                    if !terminal {
                        platform = platform.add(p.requests)?;
                    }
                }
                Classification::Worker { claim_id, .. } => {
                    let b = bindings.get(claim_id).ok_or(Unavailable::Binding)?;
                    // A terminal scheduler row does not retire a held claim or
                    // establish native quiescence; reconcile it through its port.
                    if terminal
                        || b.pod_uid != p.uid
                        || b.node_uid != p.node_uid
                        || p.job_uid != Some(b.job_uid)
                        || !used.insert(*claim_id)
                    {
                        return Err(Unavailable::Binding);
                    }
                    workers = workers.add(p.requests.max(b.reserved))?;
                }
            }
        }
        if used.len() != bindings.len() {
            return Err(Unavailable::Binding);
        }
        let remainder = i
            .allocatable
            .subtract(platform.add(reserve.resources)?.add(workers)?)?;
        Ok(Budget {
            observation_id: i.id,
            consistency: "independent-complete-lists-not-atomic",
            declared: i.declared,
            allocatable: i.allocatable,
            platform_requests: platform,
            host_reserve: reserve.resources,
            worker_liabilities: workers,
            remainder,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn profile() -> SchedulerProfile {
        SchedulerProfile::for_server(
            "v1.36.2",
            "24e2b02af5543d7910c2bb074c7264df5a8f0467",
            "1.36",
        )
        .unwrap()
    }
    fn res(cpu: u64, mem: u64) -> Resources {
        Resources {
            millicores: cpu,
            bytes: mem,
        }
    }
    #[test]
    fn allocatable_adapter_never_rounds_capacity_up() {
        for (cpu, memory, expected) in [
            ("31949999999n", "8192.999999999", res(31949, 8192)),
            ("999999n", "0.999999999", res(0, 0)),
            ("32", "8Ki", res(32000, 8192)),
        ] {
            assert_eq!(
                Resources::from_allocatable_quantities(cpu, memory),
                Ok(expected)
            );
        }
        assert_eq!(
            Resources::from_quantities("999999n", "0.999999999"),
            Ok(res(1, 1))
        );
        for (cpu, memory) in [("", "1"), ("1", "NaN"), ("-1", "1"), ("1", "1e64")] {
            assert!(Resources::from_allocatable_quantities(cpu, memory).is_err());
        }
    }

    fn node_inventory_fixture() -> Value {
        json!({
            "kind": "NodeList",
            "apiVersion": "v1",
            "metadata": {"resourceVersion": "74379730"},
            "items": [
                {"metadata": {"name": "w-2", "uid": Uuid::from_u128(3)}},
                {
                    "metadata": {"name": "w-1", "uid": Uuid::from_u128(2)},
                    "status": {
                        "capacity": {"cpu": "32", "memory": "16Ki"},
                        "allocatable": {"cpu": "31949999999n", "memory": "8Ki", "pods": "110"}
                    }
                }
            ]
        })
    }

    fn qualify_fixture(inventory: &Value) -> Result<(ListCut, Resources), Unavailable> {
        let at = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        qualify_node_inventory(
            &serde_json::to_vec(inventory).unwrap(),
            "w-1",
            Uuid::from_u128(2),
            at,
        )
    }

    #[test]
    fn node_inventory_extracts_allocatable_and_list_cut() {
        let inventory = node_inventory_fixture();
        let (cut, allocatable) = qualify_fixture(&inventory).unwrap();
        assert_eq!(allocatable, res(31949, 8192));
        assert_eq!(cut.resource_version.as_deref(), Some("74379730"));
        assert_eq!(
            cut.read_at,
            DateTime::from_timestamp(1_800_000_000, 0).unwrap()
        );
        assert!(cut.complete);
        assert!(!cut.denied);
        assert_eq!(cut.continuation, None);

        let mut empty = inventory;
        empty["metadata"]["continue"] = json!("");
        empty["metadata"]["remainingItemCount"] = json!(0);
        empty["items"][1]["status"]["allocatable"]["cpu"] = json!("0");
        assert_eq!(qualify_fixture(&empty).unwrap().1, res(0, 8192));
    }

    #[test]
    fn node_inventory_refuses_incomplete_or_malformed_source_facts() {
        for (path, replacement, expected) in [
            ("/kind", json!("List"), Unavailable::Malformed),
            ("/apiVersion", json!("v2"), Unavailable::Malformed),
            (
                "/metadata/resourceVersion",
                json!(""),
                Unavailable::Incomplete,
            ),
            ("/items", json!(null), Unavailable::Malformed),
            ("/items", json!([]), Unavailable::Incomplete),
            (
                "/items/1/status/allocatable",
                json!({"cpu":"2"}),
                Unavailable::Incomplete,
            ),
            (
                "/items/1/status/allocatable",
                json!({"memory":"8Ki"}),
                Unavailable::Incomplete,
            ),
            (
                "/items/1/status/allocatable/cpu",
                json!(32),
                Unavailable::Quantity,
            ),
            (
                "/items/1/status/allocatable/memory",
                json!("NaN"),
                Unavailable::Quantity,
            ),
        ] {
            let mut inventory = node_inventory_fixture();
            *inventory.pointer_mut(path).unwrap() = replacement;
            assert_eq!(qualify_fixture(&inventory).unwrap_err(), expected, "{path}");
        }
        for (field, replacement, expected) in [
            ("continue", json!("next-page"), Unavailable::Incomplete),
            ("continue", json!(7), Unavailable::Malformed),
            ("remainingItemCount", json!(1), Unavailable::Incomplete),
        ] {
            let mut inventory = node_inventory_fixture();
            inventory["metadata"][field] = replacement;
            assert_eq!(
                qualify_fixture(&inventory).unwrap_err(),
                expected,
                "{field}"
            );
        }
    }

    #[test]
    fn node_inventory_refuses_replaced_duplicate_and_deleting_nodes() {
        for (path, replacement, expected) in [
            (
                "/items/1/metadata/uid",
                json!(Uuid::from_u128(4)),
                Unavailable::Identity,
            ),
            (
                "/items/1/metadata/uid",
                json!(Uuid::nil()),
                Unavailable::Identity,
            ),
            (
                "/items/1/metadata/name",
                json!("w-3"),
                Unavailable::Identity,
            ),
            (
                "/items/0/metadata/name",
                json!("w-1"),
                Unavailable::Identity,
            ),
            (
                "/items/0/metadata/uid",
                json!(Uuid::from_u128(2)),
                Unavailable::Identity,
            ),
        ] {
            let mut inventory = node_inventory_fixture();
            *inventory.pointer_mut(path).unwrap() = replacement;
            assert_eq!(qualify_fixture(&inventory).unwrap_err(), expected, "{path}");
        }
        let mut inventory = node_inventory_fixture();
        inventory["items"][1]["metadata"]["deletionTimestamp"] = json!("2026-11-28T08:00:00Z");
        assert_eq!(
            qualify_fixture(&inventory).unwrap_err(),
            Unavailable::Incomplete
        );
    }

    #[test]
    fn node_inventory_refuses_inputs_past_the_observation_bounds() {
        let at = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let raw = vec![b' '; crate::resource_occupancy::MAX_BYTES + 1];
        assert_eq!(
            qualify_node_inventory(&raw, "w-1", Uuid::from_u128(2), at).unwrap_err(),
            Unavailable::Bounds
        );

        let mut inventory = node_inventory_fixture();
        inventory["items"] = json!(vec![Value::Null; crate::resource_occupancy::MAX_ROWS + 1]);
        assert_eq!(
            qualify_fixture(&inventory).unwrap_err(),
            Unavailable::Bounds
        );
    }

    #[test]
    fn api_spec_dra_and_unknown_status_container_refuse() {
        let mut pod = json!({"spec":{"containers":[{"name":"a","resources":{"requests":{"cpu":"1","memory":"1Ki"}}}]},"status":{"containerStatuses":[{"name":"absent"}]}});
        assert_eq!(scheduler_requests(&pod), Err(Unavailable::Unsupported));
        pod["status"] = json!({});
        assert!(scheduler_requests(&pod).is_ok());
        pod["spec"]["resourceClaims"] = json!([{"name":"x"}]);
        assert_eq!(scheduler_requests(&pod), Err(Unavailable::Unsupported));
    }
    fn fixture() -> (ObservationInput, ExpectedObserver, ClockWindow) {
        let at = DateTime::from_timestamp(1_800_000_000, 123_456_789).unwrap();
        let cut = ListCut {
            resource_version: Some("74379730".into()),
            read_at: at,
            complete: true,
            denied: false,
            continuation: None,
        };
        let rule = RuleRef::new(Uuid::from_u128(4), 1).unwrap();
        let worker = json!({"metadata":{"uid":Uuid::from_u128(5),"ownerReferences":[{"kind":"Job","controller":true,"uid":Uuid::from_u128(6)}]},"spec":{"nodeName":"w-1","containers":[{"name":"a","resources":{"requests":{"cpu":"2","memory":"2Ki"}}}]},"status":{"phase":"Running"}});
        let platform = json!({"metadata":{"uid":Uuid::from_u128(7)},"spec":{"nodeName":"w-1","containers":[{"name":"a","resources":{"requests":{"cpu":"1","memory":"1Ki"}}}]},"status":{"phase":"Running"}});
        let input = ObservationInput {
            id: Uuid::from_u128(1),
            cluster: "cluster-a".into(),
            node_uid: Uuid::from_u128(2),
            node_name: "w-1".into(),
            observer: "managed-forge-read".into(),
            generation: 1,
            profile: profile(),
            read_started_at: at,
            observed_at: at,
            expires_at: at + chrono::Duration::seconds(60),
            nodes: cut.clone(),
            pods: cut,
            declared: Some(res(32000, 8192)),
            allocatable: res(8000, 8192),
            host_reserve: Some(ReserveEvidence {
                observation_id: Uuid::from_u128(8),
                resources: res(500, 512),
                covers_unrequested: true,
            }),
            pod_facts: vec![
                PodFact::from_api(
                    &profile(),
                    &worker,
                    Uuid::from_u128(2),
                    Some(Classification::Worker {
                        rule: rule.clone(),
                        claim_id: Uuid::from_u128(9),
                    }),
                )
                .unwrap(),
                PodFact::from_api(
                    &profile(),
                    &platform,
                    Uuid::from_u128(2),
                    Some(Classification::Platform(rule)),
                )
                .unwrap(),
            ],
            bindings: vec![ClaimBinding {
                claim_id: Uuid::from_u128(9),
                run_id: Uuid::from_u128(10),
                job_uid: Uuid::from_u128(6),
                pod_uid: Uuid::from_u128(5),
                node_uid: Uuid::from_u128(2),
                reserved: res(2500, 1024),
            }],
            bindings_cut: Some(BindingCut {
                source: "authoritative-claim-and-native-binding-port".into(),
                consistency: "independent-port-read".into(),
                read_at: at,
                complete: true,
                denied: false,
                continuation: None,
            }),
        };
        let expected = ExpectedObserver {
            cluster: input.cluster.clone(),
            node_uid: input.node_uid,
            observer: input.observer.clone(),
            generation: 1,
        };
        (input, expected, ClockWindow::new(at, at).unwrap())
    }

    #[test]
    fn exact_worker_uid_join_counts_one_componentwise_max_liability() {
        let (input, expected, clock) = fixture();
        let budget = Observation::new(input)
            .unwrap()
            .assess(&expected, Some(clock))
            .unwrap();
        assert_eq!(budget.platform_requests, res(1000, 1024));
        assert_eq!(budget.worker_liabilities, res(2500, 2048));
        assert_eq!(budget.remainder, res(4000, 4608));
        assert_eq!(budget.consistency, "independent-complete-lists-not-atomic");
    }

    #[test]
    fn unknown_reserve_or_incomplete_lists_cannot_become_free_capacity() {
        let (mut input, expected, clock) = fixture();
        input.host_reserve = None;
        assert_eq!(
            Observation::new(input)
                .unwrap()
                .assess(&expected, Some(clock)),
            Err(Unavailable::ReserveUnknown)
        );
        let (mut input, expected, clock) = fixture();
        input.pods.complete = false;
        assert_eq!(
            Observation::new(input)
                .unwrap()
                .assess(&expected, Some(clock)),
            Err(Unavailable::Incomplete)
        );
    }

    #[test]
    fn complete_pods_do_not_prove_complete_claim_bindings() {
        for which in 0..6 {
            let (mut i, e, c) = fixture();
            match which {
                0 => i.bindings_cut = None,
                1 => i.bindings_cut.as_mut().unwrap().complete = false,
                2 => i.bindings_cut.as_mut().unwrap().denied = true,
                3 => i.bindings_cut.as_mut().unwrap().continuation = Some("next".into()),
                4 => i.bindings_cut.as_mut().unwrap().source.clear(),
                _ => i.bindings_cut.as_mut().unwrap().consistency.clear(),
            }
            assert_eq!(
                Observation::new(i).unwrap().assess(&e, Some(c)),
                Err(Unavailable::Incomplete),
                "variant {which}"
            );
        }
    }

    #[test]
    fn platform_classification_does_not_make_malformed_owner_identity_safe() {
        let p = json!({"metadata":{"uid":Uuid::from_u128(20),"ownerReferences":[{"kind":"ReplicaSet","controller":true,"uid":"malformed"}]},"spec":{"nodeName":"w-1","containers":[{"name":"a","resources":{"requests":{"cpu":"1","memory":"1"}}}]},"status":{"phase":"Running"}});
        assert!(matches!(
            PodFact::from_api(
                &profile(),
                &p,
                Uuid::from_u128(2),
                Some(Classification::Platform(
                    RuleRef::new(Uuid::from_u128(4), 1).unwrap()
                ))
            ),
            Err(Unavailable::Identity)
        ));
    }

    #[test]
    fn expiry_uncertainty_future_and_observer_replacement_are_unavailable() {
        let (input, expected, clock) = fixture();
        let observation = Observation::new(input.clone()).unwrap();
        assert_eq!(observation.assess(&expected, None), Err(Unavailable::Clock));
        for window in [
            ClockWindow::new(
                input.observed_at - chrono::Duration::nanoseconds(1),
                clock.latest,
            )
            .unwrap(),
            ClockWindow::new(clock.earliest, input.expires_at).unwrap(),
        ] {
            assert_eq!(
                observation.assess(&expected, Some(window)),
                Err(Unavailable::Clock)
            );
        }
        let mut changed = expected.clone();
        changed.generation += 1;
        assert_eq!(
            observation.assess(&changed, Some(clock)),
            Err(Unavailable::Identity)
        );
        changed = expected.clone();
        changed.node_uid = Uuid::from_u128(99);
        assert_eq!(
            observation.assess(&changed, Some(clock)),
            Err(Unavailable::Identity)
        );
        changed = expected.clone();
        changed.observer = "other-observer".into();
        assert_eq!(
            observation.assess(&changed, Some(clock)),
            Err(Unavailable::Identity)
        );
        changed = expected.clone();
        changed.cluster = "other-cluster".into();
        assert_eq!(
            observation.assess(&changed, Some(clock)),
            Err(Unavailable::Identity)
        );
        assert!(ClockWindow::new(input.expires_at, input.observed_at).is_err());
    }

    #[test]
    fn every_incomplete_list_variant_and_unknown_class_refuses() {
        for which in 0..6 {
            let (mut i, e, c) = fixture();
            match which {
                0 => i.nodes.denied = true,
                1 => i.nodes.resource_version = None,
                2 => i.pods.continuation = Some("next".into()),
                3 => i.pods.complete = false,
                4 => i.nodes.resource_version = Some("".into()),
                _ => i.nodes.complete = false,
            };
            assert_eq!(
                Observation::new(i).unwrap().assess(&e, Some(c)),
                Err(Unavailable::Incomplete)
            );
        }
        let (mut i, e, c) = fixture();
        i.pod_facts[0].classification = None;
        assert_eq!(
            Observation::new(i).unwrap().assess(&e, Some(c)),
            Err(Unavailable::Classification)
        );
    }

    #[test]
    fn exact_uid_binding_controls_reject_renames_and_duplicates() {
        for which in 0..7 {
            let (mut i, e, c) = fixture();
            match which {
                0 => i.bindings[0].job_uid = Uuid::from_u128(99),
                1 => i.bindings[0].pod_uid = Uuid::from_u128(99),
                2 => i.bindings.clear(),
                3 => {
                    let mut b = i.bindings[0].clone();
                    b.claim_id = Uuid::from_u128(99);
                    i.bindings.push(b);
                }
                4 => i.pod_facts.push(i.pod_facts[0].clone()),
                5 => i.pod_facts[0].node_uid = Uuid::from_u128(99),
                _ => i.pod_facts[0].node_name = "replacement".into(),
            }
            assert!(
                Observation::new(i)
                    .and_then(|o| o.assess(&e, Some(c)))
                    .is_err(),
                "variant {which}"
            );
        }
    }

    #[test]
    fn a_distinct_held_claim_without_its_native_pod_cannot_report_a_remainder() {
        let (mut input, expected, clock) = fixture();
        input.bindings.push(ClaimBinding {
            claim_id: Uuid::from_u128(100),
            run_id: Uuid::from_u128(101),
            job_uid: Uuid::from_u128(102),
            pod_uid: Uuid::from_u128(103),
            node_uid: input.node_uid,
            reserved: res(1000, 1024),
        });
        // Valid independent identities reach assess; constructor rejection
        // would mask the unmatched liability guard (review 8ada1f75 B1).
        let observation = Observation::new(input).unwrap();
        assert_eq!(
            observation.assess(&expected, Some(clock)),
            Err(Unavailable::Binding)
        );
    }

    #[test]
    fn either_missing_request_dimension_requires_explicit_reserve_coverage() {
        for requests in [json!({"cpu":"1"}), json!({"memory":"1Ki"})] {
            let (mut input, expected, clock) = fixture();
            let platform = json!({
                "metadata":{"uid":Uuid::from_u128(7)},
                "spec":{"nodeName":"w-1","containers":[{
                    "name":"partial","resources":{"requests":requests}
                }]},
                "status":{"phase":"Running"}
            });
            input.pod_facts[1] = PodFact::from_api(
                &profile(),
                &platform,
                input.node_uid,
                Some(Classification::Platform(
                    RuleRef::new(Uuid::from_u128(4), 1).unwrap(),
                )),
            )
            .unwrap();
            input.host_reserve.as_mut().unwrap().covers_unrequested = false;
            assert_eq!(
                Observation::new(input.clone())
                    .unwrap()
                    .assess(&expected, Some(clock)),
                Err(Unavailable::ReserveUnknown),
                "partial request {requests} must not imply bounded demand"
            );
            input.host_reserve.as_mut().unwrap().covers_unrequested = true;
            assert!(
                Observation::new(input)
                    .unwrap()
                    .assess(&expected, Some(clock))
                    .is_ok(),
                "explicit reserve coverage permits the same request {requests}"
            );
        }
    }

    #[test]
    fn terminating_is_charged_and_terminal_does_not_release_a_claim() {
        let (mut i, e, c) = fixture();
        i.pod_facts[0].terminating = true;
        assert_eq!(
            Observation::new(i.clone())
                .unwrap()
                .assess(&e, Some(c))
                .unwrap()
                .worker_liabilities,
            res(2500, 2048)
        );
        i.pod_facts[0].phase = "Succeeded".into();
        assert_eq!(
            Observation::new(i).unwrap().assess(&e, Some(c)),
            Err(Unavailable::Binding)
        );
        let (mut i, e, c) = fixture();
        i.pod_facts[1].phase = "Failed".into();
        assert_eq!(
            Observation::new(i)
                .unwrap()
                .assess(&e, Some(c))
                .unwrap()
                .platform_requests,
            res(0, 0)
        );
    }

    #[test]
    fn missing_requests_need_explicit_reserve_coverage_and_limits_do_not_fill_them() {
        let p = json!({"spec":{"containers":[{"name":"a","resources":{"limits":{"cpu":"9","memory":"9Gi"}}}]}});
        assert_eq!(scheduler_requests(&p), Ok(res(0, 0)));
        let (mut i, e, c) = fixture();
        i.pod_facts[1].unrequested = true;
        i.host_reserve.as_mut().unwrap().covers_unrequested = false;
        assert_eq!(
            Observation::new(i).unwrap().assess(&e, Some(c)),
            Err(Unavailable::ReserveUnknown)
        );
    }

    #[test]
    fn bounded_owned_facts_are_deterministic_and_totals_never_wrap() {
        let (i, e, c) = fixture();
        let before = serde_json::to_value(&i).unwrap();
        let first = Observation::new(i.clone()).unwrap();
        let mut reversed = i.clone();
        reversed.pod_facts.reverse();
        assert_eq!(
            serde_json::to_value(&first).unwrap(),
            serde_json::to_value(Observation::new(reversed).unwrap()).unwrap()
        );
        assert_eq!(before, serde_json::to_value(&i).unwrap());
        assert_eq!(first.assess(&e, Some(c)), first.assess(&e, Some(c)));
        let mut low = i.clone();
        low.allocatable = res(0, 0);
        assert_eq!(
            Observation::new(low).unwrap().assess(&e, Some(c)),
            Err(Unavailable::Oversubscribed)
        );
        let mut overflow = i.clone();
        overflow.host_reserve.as_mut().unwrap().resources = res(u64::MAX, u64::MAX);
        assert_eq!(
            Observation::new(overflow).unwrap().assess(&e, Some(c)),
            Err(Unavailable::Overflow)
        );
        let mut oversized = i;
        oversized.pod_facts =
            vec![oversized.pod_facts[0].clone(); crate::resource_occupancy::MAX_ROWS + 1];
        assert!(matches!(
            Observation::new(oversized),
            Err(Unavailable::Bounds)
        ));
        assert_eq!(
            serde_json::to_value(res(u64::MAX, u64::MAX)).unwrap(),
            json!({"millicores":u64::MAX.to_string(),"bytes":u64::MAX.to_string()})
        );
    }

    #[test]
    fn quantities_are_exact_and_status_resize_or_new_profiles_never_get_guessed() {
        assert_eq!(
            Resources::from_quantities("31950m", "8Gi").unwrap(),
            res(31950, 8 * 1024 * 1024 * 1024)
        );
        assert_eq!(
            Resources::from_quantities("1e-3", "1.5Ki").unwrap(),
            res(1, 1536)
        );
        assert_eq!(Resources::from_quantities("1n", "400m").unwrap(), res(1, 1));
        assert!(
            SchedulerProfile::for_server(
                "v1.34.2",
                "24e2b02af5543d7910c2bb074c7264df5a8f0467",
                "1.36"
            )
            .is_err()
        );
        assert!(SchedulerProfile::for_server("v1.36.2", "wrong", "1.36").is_err());
        assert!(
            SchedulerProfile::for_server(
                "v1.36.2",
                "24e2b02af5543d7910c2bb074c7264df5a8f0467",
                "1.35"
            )
            .is_err()
        );
        let mut p = json!({"spec":{"containers":[{"name":"a","resources":{"requests":{"cpu":"1","memory":"1Ki"}}}]},"status":{"resources":{"requests":{"cpu":"999"}},"containerStatuses":[{"name":"a","resources":{"requests":{"cpu":"1","memory":"1Ki"}},"allocatedResources":{"cpu":"1","memory":"1Ki"}}]}});
        assert_eq!(scheduler_requests(&p), Ok(res(1000, 1024)));
        p["status"]["containerStatuses"][0]["allocatedResources"]["cpu"] = json!("2");
        assert_eq!(scheduler_requests(&p), Err(Unavailable::Unsupported));
        for extra in [
            json!({"nodeAllocatableResourceClaimStatuses":[{"resources":{"cpu":"1"}}]}),
            json!({"conditions":[{"type":"PodResizePending","reason":"Infeasible"}]}),
            json!({"resize":"InProgress"}),
        ] {
            p["status"] = extra;
            assert_eq!(scheduler_requests(&p), Err(Unavailable::Unsupported));
        }
    }

    #[test]
    fn lifecycle_and_malformed_terminal_facts_cannot_be_silently_skipped() {
        let mut p = json!({"metadata":{"uid":Uuid::from_u128(20)},"spec":{"nodeName":"w-1","containers":[{"name":"a","resources":{"requests":{"cpu":"1","memory":"1"}}}]},"status":{"phase":"Unknown"}});
        assert!(matches!(
            PodFact::from_api(&profile(), &p, Uuid::from_u128(2), None),
            Err(Unavailable::Lifecycle)
        ));
        p["status"]["phase"] = json!("Succeeded");
        p["spec"]["containers"][0]["resources"]["requests"]["cpu"] = json!("broken");
        assert!(matches!(
            PodFact::from_api(&profile(), &p, Uuid::from_u128(2), None),
            Err(Unavailable::Quantity)
        ));
        assert!(RuleRef::new(Uuid::nil(), 1).is_err());
        assert!(RuleRef::new(Uuid::from_u128(2), 0).is_err());
    }

    #[test]
    fn restartable_init_is_added_to_regular_and_later_init_before_overhead() {
        let pod = json!({"spec": {
            "containers": [{"name":"main", "resources":{"requests":{"cpu":"500m","memory":"1Gi"}}}],
            "initContainers": [
                {"name":"sidecar", "restartPolicy":"Always", "resources":{"requests":{"cpu":"250m","memory":"128Mi"}}},
                {"name":"init", "resources":{"requests":{"cpu":"2","memory":"64Mi"}}}
            ],
            "overhead":{"cpu":"10m","memory":"16Mi"}
        }});
        assert_eq!(
            scheduler_requests(&pod),
            Ok(Resources {
                millicores: 2260,
                bytes: 1168 * 1024 * 1024,
            })
        );
    }

    #[test]
    fn fractions_aggregate_before_rounding_and_limits_are_not_requests() {
        let pod = json!({"spec":{"containers":[
            {"name":"a","resources":{"requests":{"cpu":"0.0001","memory":"0.1"},"limits":{"cpu":"9","memory":"9Gi"}}},
            {"name":"b","resources":{"requests":{"cpu":"100u","memory":"100m"}}}
        ]}});
        assert_eq!(
            scheduler_requests(&pod),
            Ok(Resources {
                millicores: 1,
                bytes: 1
            })
        );
    }

    #[test]
    fn later_sidecar_does_not_join_an_earlier_init_peak() {
        let pod = json!({"spec":{"containers":[{"name":"main","resources":{"requests":{"cpu":"500m","memory":"1"}}}],"initContainers":[
            {"name":"first","resources":{"requests":{"cpu":"2","memory":"3"}}},
            {"name":"side","restartPolicy":"Always","resources":{"requests":{"cpu":"1","memory":"1"}}}
        ]}});
        assert_eq!(
            scheduler_requests(&pod),
            Ok(Resources {
                millicores: 2000,
                bytes: 3
            })
        );
    }

    #[test]
    fn unsupported_or_malformed_inputs_never_produce_partial_demand() {
        for cpu in [
            "-1",
            "NaN",
            "1e1000",
            "1.1.1",
            "0.0000000001",
            "18446744073709551616",
        ] {
            let pod = json!({"spec":{"containers":[{"name":"a","resources":{"requests":{"cpu":cpu,"memory":"1"}}}]}});
            assert!(scheduler_requests(&pod).is_err(), "{cpu}");
        }
        for pod in [
            json!({}),
            json!({"spec":{"containers":[]}}),
            json!({"spec":{"containers":[{"name":"a"}],"resources":{"requests":{"cpu":"1"}}}}),
        ] {
            assert!(scheduler_requests(&pod).is_err());
        }
    }

    #[test]
    fn captured_136_dev_pod_resources_remain_requests_not_limits_or_usage() {
        // Resource-only fields copied from Pod UID 4a2fd5d7-1c11-4d22-b6b6-
        // ac80b076a6bc, complete PodList RV74379730. This historical fixture
        // qualifies parsing, not current cluster capacity or observed usage.
        let mut p = json!({"spec":{"containers":[
            {"name":"dev","resources":{"requests":{"cpu":"4","memory":"8Gi","ephemeral-storage":"150Gi"},"limits":{"cpu":"16","memory":"32Gi"}}},
            {"name":"postgres","resources":{"requests":{"cpu":"250m","memory":"512Mi","ephemeral-storage":"4Gi"},"limits":{"cpu":"2","memory":"4Gi"}}},
            {"name":"reclaim","resources":{"requests":{"cpu":"50m","memory":"64Mi","ephemeral-storage":"64Mi"},"limits":{"cpu":"500m","memory":"1Gi"}}}
        ]},"status":{"resources":{"requests":{"cpu":"4278m","memory":"8768Mi"}},"allocatedResources":{"cpu":"4300m","memory":"8768Mi"}}});
        let statuses:Vec<_>=p["spec"]["containers"].as_array().unwrap().iter().map(|c|json!({"name":c["name"],"resources":c["resources"],"allocatedResources":c["resources"]["requests"]})).collect();
        p["status"]["containerStatuses"] = json!(statuses);
        assert_eq!(scheduler_requests(&p), Ok(res(4300, 8768 * 1024 * 1024)));
    }

    #[test]
    fn actual_raw_missing_requests_and_deletion_timestamp_preserve_liability() {
        let (mut i, e, c) = fixture();
        let rule = RuleRef::new(Uuid::from_u128(4), 1).unwrap();
        let mut platform = json!({"metadata":{"uid":Uuid::from_u128(7)},"spec":{"nodeName":"w-1","containers":[{"name":"a","resources":{"limits":{"cpu":"1","memory":"1Ki"}}}]},"status":{"phase":"Running"}});
        i.pod_facts[1] = PodFact::from_api(
            &profile(),
            &platform,
            i.node_uid,
            Some(Classification::Platform(rule.clone())),
        )
        .unwrap();
        i.host_reserve.as_mut().unwrap().covers_unrequested = false;
        assert_eq!(
            Observation::new(i).unwrap().assess(&e, Some(c)),
            Err(Unavailable::ReserveUnknown)
        );
        let (mut i, e, c) = fixture();
        platform["metadata"]["deletionTimestamp"] = json!("2026-11-23T21:00:00Z");
        platform["spec"]["containers"][0]["resources"]["requests"] =
            json!({"cpu":"1","memory":"1Ki"});
        let fact = PodFact::from_api(
            &profile(),
            &platform,
            i.node_uid,
            Some(Classification::Platform(rule)),
        )
        .unwrap();
        assert!(fact.terminating);
        i.pod_facts[1] = fact;
        assert_eq!(
            Observation::new(i)
                .unwrap()
                .assess(&e, Some(c))
                .unwrap()
                .platform_requests,
            res(1000, 1024)
        );
    }

    #[test]
    fn scheduler_signed_unit_boundary_refuses_caps_and_wrapping() {
        let max = i64::MAX.unsigned_abs();
        assert_eq!(
            Resources::from_quantities("9223372036854775.807", "9223372036854775807"),
            Ok(res(max, max))
        );
        for (cpu, memory) in [("9223372036854775.808", "1"), ("1", "8Ei")] {
            assert_eq!(
                Resources::from_quantities(cpu, memory),
                Err(Unavailable::Overflow)
            );
        }
        let p = json!({"spec":{"containers":[
            {"name":"a","resources":{"requests":{"cpu":"5000000000000000","memory":"4Ei"}}},
            {"name":"b","resources":{"requests":{"cpu":"5000000000000000","memory":"4Ei"}}}
        ]}});
        assert_eq!(scheduler_requests(&p), Err(Unavailable::Overflow));
    }

    #[test]
    fn public_allocatable_input_cannot_bypass_scheduler_unit_bounds() {
        for allocatable in [res(u64::MAX, 8192), res(8000, u64::MAX)] {
            let (mut input, _, _) = fixture();
            input.allocatable = allocatable;
            assert!(matches!(
                Observation::new(input),
                Err(Unavailable::Overflow)
            ));
        }
    }
}
