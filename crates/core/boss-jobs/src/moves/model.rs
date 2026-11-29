//! THE PLACEMENT MODEL — the registry half of where a packet stands, as
//! one immutable value, so the moves record can tell a packet that MOVED from a
//! packet the rules RECLASSIFIED (design e5cfd464, car 1; backlog
//! e8eed4ac).
//!
//! WHY THIS EXISTS. Placement is a function of two inputs: the work (the
//! packets and their steps, which the audit log moves) and the model (the
//! evaluator, the station and routing declarations, the exact pinned
//! protocol versions and which packet is bound to which). The moves machine's
//! fold ([`super::advance`]) compares two readings and attributes every
//! change it can pin on a cause to that cause. Until now neither reading
//! said which model produced it, so a registry-only change — approvals
//! declared inbound, a packet repinned — read as a crossing citing
//! whatever event happened to name the packet in that batch, and a real
//! crossing that a reclassification cancelled read as nothing at all.
//! Measured on 2026-11-16 (triage of e8eed4ac): `Snapshot`, `Baseline`
//! and `Tick` carry no model identity, and `current_mover_version` hashes
//! source, never the mutable registry rows placement reads.
//!
//! THE RULE (e5cfd464): for a batch that changes work AND model, evaluate
//! P(old model, old work), P(old model, new work), P(new model, new
//! work) through the one evaluator. The first comparison is ordinary
//! movement, citing the real causes; the second is a reclassification,
//! naming both model identities and both cuts and carrying no instant —
//! nothing here may invent a triage or a crossing time. Work first, model
//! second is the declared accounting convention, not a claim about
//! wall-clock order.
//!
//! WHAT THIS CAR IS NOT. This module is pure and is not yet wired:
//! `http/moves.rs::run_mover` still runs [`super::advance`] and persists
//! no checkpoint. Wiring the moves machine, the Postgres checkpoint and outbox,
//! restart from the durable checkpoint and the API's evidence are car 2
//! of the plan.

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::{Baseline, Cause, MovesError, Reading, Snapshot, Tick, Where, advance, carried};

/// The prefix of every model identity, so a reader can tell the scheme
/// apart from the moves source hash ([`super::mover_version`]).
pub const MODEL_ID_PREFIX: &str = "placement-model-v1";

/// A model's identity: the digest of its canonical manifest
/// ([`PlacementModel::of`]).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ModelId(pub String);

impl std::fmt::Display for ModelId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Which exact protocol version one packet is pinned to.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Binding {
    pub kind: String,
    pub version: i32,
}

impl Binding {
    /// The key the manifest retains the version's spec under.
    pub fn key(&self) -> String {
        format!("{}@v{}", self.kind, self.version)
    }
}

/// EVERYTHING the evaluator reads besides the work, retained whole — a
/// digest alone could not say what changed between two generations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    /// The evaluator contract that places packets under this model.
    pub evaluator: String,
    /// Named registry artifacts read at the cut — station rows, routing
    /// declarations, which kinds are inbound — each as it was read.
    pub declarations: BTreeMap<String, Value>,
    /// The spec of every protocol version a binding names
    /// ([`Binding::key`]), and only those.
    pub protocols: BTreeMap<String, Value>,
    /// packet -> the version it is pinned to, at the cut.
    pub bindings: BTreeMap<String, Binding>,
}

/// ONE IMMUTABLE PLACEMENT MODEL: a manifest and the identity derived
/// from it. Built only by [`PlacementModel::of`], so the two cannot
/// disagree.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PlacementModel {
    id: ModelId,
    manifest: Manifest,
}

impl PlacementModel {
    pub fn of(manifest: Manifest) -> Self {
        use sha2::{Digest, Sha256};
        let mut canonical = String::new();
        write_canonical(&manifest_value(&manifest), &mut canonical);
        let digest = Sha256::digest(canonical.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        PlacementModel {
            id: ModelId(format!("{MODEL_ID_PREFIX}:{digest}")),
            manifest,
        }
    }

    pub fn id(&self) -> &ModelId {
        &self.id
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn binding(&self, packet: &str) -> Option<&Binding> {
        self.manifest.bindings.get(packet)
    }

    /// The spec of the protocol version `packet` is pinned to.
    pub fn protocol(&self, packet: &str) -> Option<&Value> {
        self.binding(packet)
            .and_then(|b| self.manifest.protocols.get(&b.key()))
    }

    /// THE OLD MODEL OVER THE NEW CUT — the middle reading,
    /// P(old model, new work). Every packet the old model bound keeps
    /// its old binding (a repin is the model's change, judged second);
    /// a packet it never bound is admitted under the binding it arrived
    /// with, which is ordinary admission; a packet the new cut no longer
    /// holds has nothing to place. Evaluator and declarations are the
    /// old model's.
    pub fn bridge(&self, next: &PlacementModel) -> PlacementModel {
        let bindings: BTreeMap<String, Binding> = next
            .manifest
            .bindings
            .iter()
            .map(|(p, b)| (p.clone(), self.binding(p).unwrap_or(b).clone()))
            .collect();
        let protocols = bindings
            .values()
            .map(Binding::key)
            .filter_map(|key| {
                self.manifest
                    .protocols
                    .get(&key)
                    .or_else(|| next.manifest.protocols.get(&key))
                    .map(|spec| (key, spec.clone()))
            })
            .collect();
        PlacementModel::of(Manifest {
            evaluator: self.manifest.evaluator.clone(),
            declarations: self.manifest.declarations.clone(),
            protocols,
            bindings,
        })
    }
}

fn manifest_value(m: &Manifest) -> Value {
    let bindings = m
        .bindings
        .iter()
        .map(|(p, b)| {
            let pin: serde_json::Map<String, Value> = [
                ("kind".to_string(), Value::String(b.kind.clone())),
                ("version".to_string(), Value::from(b.version)),
            ]
            .into_iter()
            .collect();
            (p.clone(), Value::Object(pin))
        })
        .collect();
    let object = |map: &BTreeMap<String, Value>| {
        Value::Object(map.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
    };
    let root: serde_json::Map<String, Value> = [
        ("evaluator".to_string(), Value::String(m.evaluator.clone())),
        ("declarations".to_string(), object(&m.declarations)),
        ("protocols".to_string(), object(&m.protocols)),
        ("bindings".to_string(), Value::Object(bindings)),
    ]
    .into_iter()
    .collect();
    Value::Object(root)
}

/// Sorted-key JSON, whatever map order `serde_json` was built with: a
/// feature another crate turns on (`preserve_order`) must not change an
/// identity.
fn write_canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(map) => {
            let keys: BTreeSet<&String> = map.keys().collect();
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(k.clone()).to_string());
                out.push(':');
                if let Some(child) = map.get(k) {
                    write_canonical(child, out);
                }
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}

/// What the resolver is handed: each registry read as it came back. A
/// read that failed is an `Err` (or `None` for the pinned protocols),
/// never an empty value — that is the whole point of the type.
#[derive(Debug, Clone)]
pub struct ModelInputs<'a, S> {
    pub evaluator: String,
    pub declarations: BTreeMap<String, Result<Value, String>>,
    /// The exact pinned versions read, keyed (kind, version) — the shape
    /// of [`crate::regions::PinnedProtocols`].
    pub protocols: Option<&'a BTreeMap<(String, i32), Result<S, String>>>,
    pub bindings: Result<BTreeMap<String, Binding>, String>,
}

/// Why no model could be resolved: every missing or malformed input,
/// named, in a deterministic order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unavailable {
    pub reasons: Vec<String>,
}

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the placement model is unavailable: {}",
            self.reasons.join("; ")
        )
    }
}

/// RESOLVE the model from exactly what was read, or refuse naming what
/// was not. A binding whose version was not read is PARTIAL and a version
/// that read as an error is MALFORMED: either refuses, because a model
/// missing one packet's protocol would place that packet by a guess.
pub fn resolve<S: Serialize>(inputs: &ModelInputs<'_, S>) -> Result<PlacementModel, Unavailable> {
    let mut reasons = Vec::new();
    let mut declarations = BTreeMap::new();
    for (name, read) in &inputs.declarations {
        match read {
            Ok(v) => {
                declarations.insert(name.clone(), v.clone());
            }
            Err(why) => reasons.push(format!("declaration {name} could not be read: {why}")),
        }
    }
    let Some(pinned) = inputs.protocols else {
        reasons.push("the pinned protocols could not be read".into());
        if let Err(why) = &inputs.bindings {
            reasons.push(format!("the packet bindings could not be read: {why}"));
        }
        return Err(Unavailable { reasons });
    };
    let bindings = match &inputs.bindings {
        Ok(b) => b.clone(),
        Err(why) => {
            reasons.push(format!("the packet bindings could not be read: {why}"));
            return Err(Unavailable { reasons });
        }
    };
    let mut protocols = BTreeMap::new();
    let mut judged = BTreeSet::new();
    for (packet, b) in &bindings {
        let key = b.key();
        match pinned.get(&(b.kind.clone(), b.version)) {
            None => reasons.push(format!("{packet} binds {key}, which was not read")),
            Some(Err(why)) => {
                if judged.insert(key.clone()) {
                    reasons.push(format!("{key} could not be read: {why}"));
                }
            }
            Some(Ok(spec)) => match serde_json::to_value(spec) {
                Ok(v) => {
                    protocols.insert(key, v);
                }
                Err(e) => {
                    if judged.insert(key.clone()) {
                        reasons.push(format!("{key} could not be retained: {e}"));
                    }
                }
            },
        }
    }
    if !reasons.is_empty() {
        return Err(Unavailable { reasons });
    }
    Ok(PlacementModel::of(Manifest {
        evaluator: inputs.evaluator.clone(),
        declarations,
        protocols,
        bindings,
    }))
}

/// What the moves machine holds between ticks, durably: the audit cut, the model
/// that placed it, and the placement. The cut is the replayable
/// work-state reference — work is re-read from the log, never stored.
#[derive(Debug, Clone, PartialEq)]
pub struct Checkpoint {
    pub cursor: i64,
    pub model: PlacementModel,
    pub snapshot: Snapshot,
}

/// One tick's evidence, with the model resolved from the same cut as the
/// work. An unresolved model rides as its refusal.
#[derive(Debug, Clone)]
pub struct ModelTick<W> {
    pub head: i64,
    pub causes: Vec<Cause>,
    pub truncated: bool,
    pub model: Result<PlacementModel, Unavailable>,
    pub work: W,
}

/// ONE PACKET THE NEW MODEL PLACES ELSEWHERE, over the same work. It
/// carries no instant: a reclassification happened at no time in the
/// work's record, and writing one would invent a crossing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reclassified {
    pub packet: String,
    pub kind: String,
    pub from: Option<String>,
    pub to: Option<String>,
    /// The pin the old model placed it under, and the new one — unequal
    /// on a repin, which is then the evidence for the change.
    pub pinned_before: Option<Binding>,
    pub pinned_after: Option<Binding>,
}

/// A RECORDED MODEL TRANSITION: both identities, both cuts, every packet
/// it reclassified. Its id is derived from those four, so a replay names
/// the same transition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transition {
    pub id: Uuid,
    pub previous: ModelId,
    pub next: ModelId,
    pub from_cursor: i64,
    pub to_cursor: i64,
    pub reclassified: Vec<Reclassified>,
}

/// The deterministic identity of the transition between two models over
/// one interval of the log.
pub fn transition_id(previous: &ModelId, next: &ModelId, from: i64, to: i64) -> Uuid {
    Uuid::new_v5(
        &Uuid::NAMESPACE_OID,
        format!("boss:placement-model-transition:{previous}|{next}|{from}|{to}").as_bytes(),
    )
}

/// What one tick concluded.
#[derive(Debug, Clone, PartialEq)]
pub enum Observation {
    /// No model: the last checkpoint stands, and nothing is recorded.
    Unavailable(Unavailable),
    /// No checkpoint to compare against; what this reading does not cover.
    Initial { coverage: String },
    /// Neither crossings nor reclassification can be judged across this
    /// interval. Named, with both identities — never a silent resync.
    Gap {
        reason: String,
        previous: ModelId,
        next: ModelId,
        from_cursor: i64,
        to_cursor: i64,
    },
    /// Ordinary crossings, and the transition when the model changed.
    Advanced {
        moves: Vec<super::Move>,
        transition: Option<Transition>,
    },
}

/// THE FOLD, WITH THE MODEL AS AN INPUT. `place` is the one evaluator,
/// and `evaluator` names its contract; a checkpoint whose model names
/// another evaluator cannot be re-evaluated, so that interval is a gap.
///
/// 1. No model resolved: the checkpoint returned is the one passed in,
///    untouched, and nothing is recorded.
/// 2. No checkpoint: this reading is the first, and says what it does not
///    cover.
/// 3. An old evaluator this machine does not run, a log that moved back, or
///    a batch past [`super::MAX_BATCH`]: a named [`Observation::Gap`].
/// 4. Otherwise ORDINARY MOVEMENT is the existing fold ([`advance`]) from
///    the checkpoint's reading to P(old model, new work) — the old model
///    bridged over the new cut ([`PlacementModel::bridge`]) — so every
///    crossing cites its real cause. When the bridged model IS the new
///    one, only admission happened and no transition is recorded.
///    Otherwise every packet whose place differs between P(old model,
///    new work) and P(new model, new work), neither unknown, is
///    RECLASSIFIED under one [`Transition`].
///    If either placement is unknown, the old checkpoint stands until
///    the model change can be judged; carrying an old place into a new
///    model would turn recovery into an ordinary crossing (87807962).
pub fn observe<W>(
    checkpoint: Option<&Checkpoint>,
    tick: ModelTick<W>,
    evaluator: &str,
    place: impl Fn(&PlacementModel, &W) -> Snapshot,
) -> (Option<Checkpoint>, Observation) {
    let ModelTick {
        head,
        causes,
        truncated,
        model,
        work,
    } = tick;
    let model = match model {
        Ok(m) if m.manifest.evaluator == evaluator => m,
        Ok(m) => {
            let why = Unavailable {
                reasons: vec![format!(
                    "the model names evaluator {}, and this machine runs {evaluator}",
                    m.manifest.evaluator
                )],
            };
            return (checkpoint.cloned(), Observation::Unavailable(why));
        }
        Err(why) => return (checkpoint.cloned(), Observation::Unavailable(why)),
    };
    let fresh = |model: PlacementModel| Checkpoint {
        cursor: head,
        snapshot: place(&model, &work),
        model,
    };
    let Some(prev) = checkpoint else {
        let coverage = format!(
            "no durable checkpoint: nothing before log position {head} is covered, and no \
             placement model before {} is named",
            model.id
        );
        return (Some(fresh(model)), Observation::Initial { coverage });
    };
    let gap = |reason: String, model: PlacementModel| {
        let seen = Observation::Gap {
            reason,
            previous: prev.model.id.clone(),
            next: model.id.clone(),
            from_cursor: prev.cursor,
            to_cursor: head,
        };
        (Some(fresh(model)), seen)
    };
    if prev.model.manifest.evaluator != evaluator {
        let reason = format!(
            "the previous model's evaluator {} is not retained by this machine ({evaluator}), so \
             neither crossings nor reclassification after log position {} can be judged",
            prev.model.manifest.evaluator, prev.cursor
        );
        return gap(reason, model);
    }
    let bridged = prev.model.bridge(&model);
    let before = place(&bridged, &work);
    let (middle, reading) = advance(
        Some(&Baseline {
            cursor: prev.cursor,
            snapshot: prev.snapshot.clone(),
        }),
        Tick {
            head,
            causes,
            truncated,
            snapshot: before.clone(),
        },
    );
    // A backwards log or a flood: `advance` refuses to diff across it,
    // and so does this fold — with both models named.
    let moves = match reading {
        Reading::Moves(found) => found,
        Reading::Resync(reason) => return gap(reason, model),
    };
    if bridged.id == model.id {
        let next = Checkpoint {
            cursor: middle.cursor,
            model,
            snapshot: middle.snapshot,
        };
        let seen = Observation::Advanced {
            moves,
            transition: None,
        };
        return (Some(next), seen);
    }
    let after = place(&model, &work);
    let unknown: Vec<String> = before
        .places
        .keys()
        .chain(before.aboard.keys())
        .chain(after.places.keys())
        .chain(after.aboard.keys())
        .chain(prev.model.manifest.bindings.keys())
        .chain(model.manifest.bindings.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|packet| {
            before.place(packet) == Where::Unknown || after.place(packet) == Where::Unknown
        })
        .map(|packet| {
            format!(
                "packet {packet} has unknown placement across models {} -> {} at log positions {} -> {head}",
                prev.model.id, model.id, prev.cursor
            )
        })
        .collect();
    if !unknown.is_empty() {
        return (
            Some(prev.clone()),
            Observation::Unavailable(Unavailable { reasons: unknown }),
        );
    }
    let after = carried(&middle.snapshot, after);
    let transition = Transition {
        id: transition_id(&prev.model.id, &model.id, prev.cursor, head),
        previous: prev.model.id.clone(),
        next: model.id.clone(),
        from_cursor: prev.cursor,
        to_cursor: head,
        reclassified: reclassify(&middle.snapshot, &after, &bridged, &model),
    };
    let next = Checkpoint {
        cursor: head,
        model,
        snapshot: after,
    };
    let seen = Observation::Advanced {
        moves,
        transition: Some(transition),
    };
    (Some(next), seen)
}

/// Every packet placed differently by two models over ONE cut of work,
/// both readings knowing where it is, in packet order.
fn reclassify(
    before: &Snapshot,
    after: &Snapshot,
    was: &PlacementModel,
    is: &PlacementModel,
) -> Vec<Reclassified> {
    let packets: BTreeSet<&String> = before
        .places
        .keys()
        .chain(before.aboard.keys())
        .chain(after.places.keys())
        .chain(after.aboard.keys())
        .collect();
    packets
        .into_iter()
        .filter_map(|p| {
            let (from, to) = (before.place(p), after.place(p));
            if from == to || from == Where::Unknown || to == Where::Unknown {
                return None;
            }
            let kind = after
                .facts
                .get(p)
                .or_else(|| before.facts.get(p))
                .map(|f| f.kind.clone())
                .unwrap_or_default();
            Some(Reclassified {
                packet: p.clone(),
                kind,
                from: from.region().map(str::to_string),
                to: to.region().map(str::to_string),
                pinned_before: was.binding(p).cloned(),
                pinned_after: is.binding(p).cloned(),
            })
        })
        .collect()
}

/// ONE ATOMIC COMMIT: the ordinary moves, the transition, and the next
/// checkpoint, fenced on the checkpoint the fold started from.
#[derive(Debug, Clone, PartialEq)]
pub struct Commit {
    /// The (cursor, model) the fold read; `None` for a first reading.
    pub fence: Option<(i64, ModelId)>,
    pub checkpoint: Checkpoint,
    pub moves: Vec<super::Move>,
    pub transition: Option<Transition>,
}

impl Commit {
    /// The commit an observation owes, or `None` when it owes nothing
    /// (an unavailable model commits no checkpoint).
    pub fn of(
        previous: Option<&Checkpoint>,
        next: Option<Checkpoint>,
        seen: &Observation,
    ) -> Option<Commit> {
        let checkpoint = next?;
        let (moves, transition) = match seen {
            Observation::Unavailable(_) => return None,
            Observation::Initial { .. } | Observation::Gap { .. } => (Vec::new(), None),
            Observation::Advanced { moves, transition } => (moves.clone(), transition.clone()),
        };
        Some(Commit {
            fence: previous.map(|c| (c.cursor, c.model.id().clone())),
            checkpoint,
            moves,
            transition,
        })
    }
}

/// What a commit did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Committed {
    Applied,
    /// This exact commit had already landed: nothing written twice.
    Replayed,
    /// Another moves machine advanced the checkpoint first; nothing written.
    Fenced {
        holder: Option<(i64, ModelId)>,
    },
}

/// THE CHECKPOINT/TRANSITION PORT. `commit` is all-or-nothing and
/// compare-and-set on [`Commit::fence`].
#[async_trait]
pub trait PlacementCheckpoints: Send + Sync {
    async fn load(&self) -> Result<Option<Checkpoint>, MovesError>;
    async fn commit(&self, commit: &Commit) -> Result<Committed, MovesError>;
}

#[derive(Default)]
struct Held {
    checkpoint: Option<Checkpoint>,
    manifests: BTreeMap<ModelId, Manifest>,
    moves: BTreeMap<(Uuid, String), super::Move>,
    transitions: BTreeMap<Uuid, Transition>,
}

/// The in-memory adapter, for the fold's tests and any caller without a
/// database.
#[derive(Default)]
pub struct InMemoryCheckpoints {
    held: std::sync::Mutex<Held>,
}

impl InMemoryCheckpoints {
    /// A retained manifest, by identity.
    pub fn manifest(&self, id: &ModelId) -> Option<Manifest> {
        self.held
            .lock()
            .ok()
            .and_then(|h| h.manifests.get(id).cloned())
    }

    pub fn moves(&self) -> Vec<super::Move> {
        self.held
            .lock()
            .map(|h| h.moves.values().cloned().collect())
            .unwrap_or_default()
    }

    pub fn transitions(&self) -> Vec<Transition> {
        self.held
            .lock()
            .map(|h| h.transitions.values().cloned().collect())
            .unwrap_or_default()
    }
}

fn poisoned<T>(_: T) -> MovesError {
    MovesError::Storage("the in-memory checkpoint lock was poisoned".into())
}

#[async_trait]
impl PlacementCheckpoints for InMemoryCheckpoints {
    async fn load(&self) -> Result<Option<Checkpoint>, MovesError> {
        Ok(self.held.lock().map_err(poisoned)?.checkpoint.clone())
    }

    /// Compare-and-set on the fence, then every write under one lock: a
    /// reader sees all of a commit or none of it. The commit that already
    /// stands is a replay and writes nothing; any other mismatch is a
    /// competitor's checkpoint, and this commit is refused whole.
    async fn commit(&self, commit: &Commit) -> Result<Committed, MovesError> {
        let mut held = self.held.lock().map_err(poisoned)?;
        let holder = held
            .checkpoint
            .as_ref()
            .map(|c| (c.cursor, c.model.id().clone()));
        if holder != commit.fence {
            if held.checkpoint.as_ref() == Some(&commit.checkpoint) {
                return Ok(Committed::Replayed);
            }
            return Ok(Committed::Fenced { holder });
        }
        let model = &commit.checkpoint.model;
        held.manifests
            .insert(model.id().clone(), model.manifest().clone());
        for m in &commit.moves {
            held.moves
                .insert((m.cause_event_id, m.packet.clone()), m.clone());
        }
        if let Some(t) = &commit.transition {
            held.transitions.insert(t.id, t.clone());
        }
        held.checkpoint = Some(commit.checkpoint.clone());
        Ok(Committed::Applied)
    }
}

#[cfg(test)]
#[path = "model_tests.rs"]
mod tests;
