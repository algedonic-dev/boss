//! Step type registry — maps `kind` strings to schemas, UX treatment,
//! and validation logic. Decision record:
//! `docs/architecture-decisions.md` §Step types are property bundles.
//!
//! Every registered step type has:
//! - A unique `kind` string
//! - A human-readable label and category
//! - A UX treatment hint (inline, expanded, full-screen)
//! - A set of required and optional metadata keys
//! - A validation function that checks metadata on write
//!
//! Unknown kinds are accepted (deliberately permissive) but
//! rendered as generic with no metadata validation.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::OnceLock;

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// UX treatment hint for the frontend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StepUx {
    Inline,
    Expanded,
    FullScreen,
}

/// Category grouping for step types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StepCategory {
    Coordination,
    Operations,
    Commercial,
    Logistics,
    Admin,
}

/// How this kind of step completes — a human executor, an automated
/// agent. A domain fact about the work, not engine config (the same
/// executor model the human-powered-state-machine framing rests on:
/// "executors are humans and agents"). `Human` (default) is the
/// labor/judgment path — the assignment dispatcher routes it to a
/// role-matched Employee and the workforce drives it at human pace.
/// `Agent` is computer-speed automation or a decision: the dispatcher
/// executes it itself on `step.ready` (read state, decide, complete)
/// instead of assigning it, and the human workforce never pulls it. Gate
/// kinds (`demand-gate`, `availability-gate`) and routine automated
/// actions are `Agent`; brewing, QC, picks, sign-offs are `Human`.
///
/// How a step reaches `completed` — the one closed
/// axis of the step alphabet. Sign-off requirements compose with any
/// variant; they are completion-contract clauses, not authorities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Completion {
    /// An operator holding `authority_role` completes it. Default.
    #[default]
    Human,
    /// An agent computes the decision; with an `outcome` enum field
    /// this is a gate (fork point) resolved by `gate_resolve`.
    Agent,
    /// The D7 delegate contract: the child Job's close completes it.
    ChildJob,
    /// A bound external source's event completes it. Binding: the
    /// jobs API rejects manual completion; the policy-gated operator
    /// override is its own audited action.
    External,
    /// Trigger special case: describes job-creation
    /// conditions, auto-completed at materialization, no completion
    /// logic of its own.
    AutoOnMaterialize,
}

/// Whether completion's effect shares the step row/outbox transaction.
/// Inline effects need a separately proved lifecycle before the conditional door.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ConditionalCompletion {
    #[default]
    RowAndOutbox,
    InlineEffect,
}

/// A metadata field descriptor.
///
/// `field_type` carries the whole value shape, including the variants
/// of an enum (pipe-joined, e.g. `"pass|fail|conditional"`). Consumers
/// that need to synthesize or validate a value read it directly —
/// there is no second hint field to keep in sync with it.
#[derive(Debug, Clone, Serialize)]
pub struct FieldSpec {
    pub name: &'static str,
    pub field_type: &'static str,
    pub required: bool,
    pub description: &'static str,
    /// What this field may never hold, judged at every door that writes
    /// step metadata and again at done
    /// ([`StepRegistry::refused_values`]). Absent (the default) means
    /// nothing beyond its type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refuses: Option<RefusedValue>,
}

/// A class of value a step-type field declares it never holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RefusedValue {
    /// The field names a credential, and its value is refused by its
    /// shape ([`crate::credential_shape`]; backlog e9e1bdcb).
    CredentialValue,
}

/// A registered step type — the schema, UX treatment, and **observed
/// properties** of one kind of work.
///
/// The fields below `fields` are not simulator configuration. They're
/// learnable facts about *performing this kind of work* — how long it
/// typically takes, which roles do it, how often it stalls — every one
/// of which is derivable from the audit_log of real Jobs (actual
/// durations, actual assignees, actual stalls). The simulator is just
/// one **consumer**: it reads them to simulate the human/agent actor
/// realistically. The assignment dispatcher reads `required_roles` the
/// same way. Treat them as domain metadata about the work, not engine
/// knobs.
#[derive(Debug, Clone, Serialize)]
pub struct StepType {
    pub kind: &'static str,
    pub label: &'static str,
    pub category: StepCategory,
    pub ux: StepUx,
    pub version: u32,
    pub description: &'static str,
    pub fields: Vec<FieldSpec>,
    /// How long this kind of work typically takes (active → done), in
    /// hours — derivable from the audit_log's actual durations.
    /// Consumers like the simulator read it to time completions
    /// realistically (sampling within `× (1 ± typical_duration_jitter)`).
    /// `None` = the duration isn't fixed by the kind; defer to a
    /// per-Job value in metadata (`generic`, `sub-job`, `task`).
    pub typical_duration_hours: Option<f64>,
    /// The natural spread in that duration. 0.3 → values land in
    /// [0.7, 1.3] × the typical. Ignored when `typical_duration_hours`
    /// is `None`.
    pub typical_duration_jitter: f64,
    /// Which roles perform this work — Class registry codes (under
    /// `subject_kind='employee', member_attribute='role'`). A domain
    /// fact about the work; the assignment dispatcher reads it to route
    /// the step to a matching Employee, and the simulator reads it to
    /// pick a realistic actor. Empty = anyone in the roster. Per-Job
    /// overrides ride on the Workflow step's `authority_role`.
    pub required_roles: &'static [&'static str],
    /// How often this kind of work stalls on an external dependency
    /// (parts, a signature, a vendor reply) instead of completing — an
    /// empirical property of the work, learnable from the event log.
    /// `0.0` (default) = it never stalls. The simulator reads it to
    /// model realistic stalls by deferring a completion to a later tick.
    pub block_probability: f64,
    /// Whether this kind of work is performed by a human or an automated
    /// agent. The assignment dispatcher reads it to decide whether to
    /// route the step to an Employee (`Human`) or execute it itself at
    /// computer speed on `step.ready` (`Agent`); the workforce reads it to
    /// skip agent steps. Defaults to `Human`.
    pub completion: Completion,
    pub conditional_completion: ConditionalCompletion,
    /// The floor a Workflow cannot go below. A kind that is always a
    /// human-presence act says so once here instead of relying on
    /// every protocol author to remember.
    #[serde(default)]
    pub assurance_floor: boss_core::job::Assurance,
    /// Which render surface mounts this kind: an id
    /// into the surface table — platform-shipped components and
    /// tenant StepPlugins are the two suppliers. "generic" renders
    /// the default fields/notes surface.
    pub surface: &'static str,
    /// Role codes that must each stamp the step in its current shape
    /// before completion (the sign-off contract). Registry-level default;
    /// Workflows may extend per step. Empty = no sign-offs required.
    pub sign_offs_required: &'static [&'static str],
    /// Is completing this kind a DECISION — a verdict someone renders —
    /// rather than work someone performs? David decided the split twice
    /// on the same day (2026-08-19): My Day partitions "yours to decide"
    /// from "yours because you own it" (d598681f), and assignment
    /// routes decisions to the role's human holder while executable
    /// work defaults to an agent (291a73a7, option c). Both consumers
    /// read THIS flag — the client's interim kind roster documented
    /// exactly this field as its upgrade path (CLAUDE.md §9a: one fact,
    /// one home).
    #[serde(default)]
    pub decision_shaped: bool,
}

impl StepType {
    /// A structural MARKER — state the machine reaches on its own, not
    /// work an executor performs: no role and zero typical duration
    /// (`trigger` / `outcome` / `milestone`). The dispatcher completes
    /// one the instant it goes ready (`complete-marker-on-step-ready`,
    /// through `jobs.complete_step`); `task` is excluded because its
    /// duration is unset, which is real work of unknown length. ONE
    /// definition, read by that handler and by the no-orphan-steps
    /// check (`orphan_steps`), so the two cannot disagree about which
    /// steps are a person's.
    pub fn is_marker(&self) -> bool {
        self.required_roles.is_empty() && self.typical_duration_hours.is_some_and(|h| h <= 0.0)
    }

    /// A GATE — an `outcome` enum the Workflow forks on. It may carry the
    /// marker shape, but `gate.resolve` must compute its outcome from real
    /// stock first, so nothing completes one on readiness alone.
    pub fn is_gate(&self) -> bool {
        self.fields.iter().any(|f| f.name == "outcome")
    }

    /// A marker the SYSTEM completes the moment it is ready: the marker
    /// shape, not a gate, and not a trigger (`auto-on-materialize`: the
    /// firing one is born completed, so materialization owns it). ONE
    /// definition, read by `jobs.complete_step` on `step.ready.*` and by
    /// the readiness sweep that completes a ready marker whose event was
    /// lost (backlog ee399c2c), so the event and its recovery cannot
    /// disagree about which steps are a person's.
    pub fn completes_itself_when_ready(&self) -> bool {
        self.is_marker() && !self.is_gate() && self.completion != Completion::AutoOnMaterialize
    }
}

/// A completion refused 400 for a missing required field is a marker that
/// owes a value only a person can supply — not a fault to retry. Read by
/// both writers that complete a ready marker (`jobs.complete_step` and the
/// readiness sweep, backlog ee399c2c), beside the validator that writes
/// the message it reads, so the two cannot drift apart from it.
pub fn needs_a_person(status: u16, text: &str) -> bool {
    status == 400 && text.contains("required field") && text.contains("is missing")
}

/// Validation error for step metadata.
#[derive(Debug, Clone)]
pub struct ValidationError {
    pub field: String,
    pub message: String,
}

impl std::fmt::Display for ValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.field, self.message)
    }
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

/// The step type registry. Built once at startup, immutable thereafter.
pub struct StepRegistry {
    types: HashMap<&'static str, StepType>,
}

impl StepRegistry {
    /// Build the v1 registry with every shipped step type — the
    /// state-machine-shape alphabet **plus** the company-modeling
    /// kinds that fire side effects into module-tier services
    /// (commerce, ledger, inventory, people, shipping, products).
    ///
    /// Most v1 deployments want this. Non-company tenants (research
    /// lab, robot fleet) opt out via `StepRegistry::core_v1()` to
    /// avoid shipping kinds whose side-effect handlers reference
    /// services they don't deploy.
    pub fn v1() -> Self {
        Self::from_types(all_v1_types())
    }

    /// Build the v1 registry with **only** state-machine-shape kinds
    /// — those with no side-effect dispatch into module-tier
    /// services. Use this for tenants that don't deploy the
    /// commerce/ledger/inventory/people/shipping/products module
    /// crates. Today: 27 kinds (coordination + generic transitions
    /// + sign-off + scheduling + acknowledgment-style data
    /// templates); the remaining 12 (`billing`, `bill-approval`,
    /// `tax-remittance`, `payroll-release`, `production-consume`,
    /// `production-produce`, `hr-hire`, `hr-terminate`,
    /// `procurement`, `shipment`, `receiving`, `repair`) live in
    /// [`company_modeling_v1_types`] and require the matching
    /// module services to be running.
    pub fn core_v1() -> Self {
        Self::from_types(core_v1_types())
    }

    /// Build a registry from an explicit list. Mostly used by
    /// tests that want to exercise non-default field values
    /// (block_probability, …) without
    /// dragging in the entire v1 catalog.
    pub fn from_types(specs: Vec<StepType>) -> Self {
        let mut types = HashMap::new();
        for st in specs {
            types.insert(st.kind, st);
        }
        Self { types }
    }

    /// Look up a step type by kind. Returns None for unknown kinds.
    pub fn get(&self, kind: &str) -> Option<&StepType> {
        self.types.get(kind)
    }

    /// All registered step types, sorted by category then kind.
    pub fn all(&self) -> Vec<&StepType> {
        let mut v: Vec<&StepType> = self.types.values().collect();
        v.sort_by(|a, b| {
            format!("{:?}", a.category)
                .cmp(&format!("{:?}", b.category))
                .then(a.kind.cmp(b.kind))
        });
        v
    }

    /// Validate step metadata against the registered schema.
    /// Returns Ok(()) for unknown kinds (permissive per D1).
    /// Returns Err with validation errors for known kinds with bad metadata.
    /// Validate step-authored fields (inline authoring) —
    /// the union partner of [`validate_metadata`]: required-at-done
    /// presence + the same per-type value checks.
    pub fn validate_authored_fields(
        fields: &[boss_core::job::StepField],
        metadata: &serde_json::Value,
    ) -> Result<(), Vec<ValidationError>> {
        if fields.is_empty() {
            return Ok(());
        }
        let obj = match metadata.as_object() {
            Some(o) => o,
            None => {
                return Err(vec![ValidationError {
                    field: "(root)".into(),
                    message: "metadata must be a JSON object".into(),
                }]);
            }
        };
        let mut errors = Vec::new();
        for field in fields {
            // The sibling-enum exception (design 5415496a Q1) is judged
            // on the candidate metadata, here, before any status or
            // outbox write — so a completion that does not name a
            // declared value is refused exactly as before.
            let excepted = field
                .optional_when
                .as_ref()
                .is_some_and(|w| w.holds(metadata));
            if field.required && !excepted && !obj.contains_key(&field.name) {
                errors.push(ValidationError {
                    field: field.name.clone(),
                    message: format!("required field '{}' is missing", field.name),
                });
            }
            if let Some(value) = obj.get(&field.name)
                && let Err(e) = validate_field_type(&field.name, &field.field_type, value)
            {
                errors.push(e);
            }
            // SHAPE at done, the executor-side twin of the filer-time
            // check in registry.rs: every element carries each item key
            // as a non-empty string, a miss named by index.
            if let Some(items) = obj.get(&field.name).and_then(|v| v.as_array())
                && !field.item_keys.is_empty()
            {
                for (i, item) in items.iter().enumerate() {
                    for key in &field.item_keys {
                        let present = item
                            .get(key.as_str())
                            .and_then(|v| v.as_str())
                            .is_some_and(|s| !s.trim().is_empty());
                        if !present {
                            errors.push(ValidationError {
                                field: format!("{}[{i}].{key}", field.name),
                                message: format!("element {i} of '{}' has no '{key}'", field.name),
                            });
                        }
                    }
                }
            }
            // ONE OF, at done: an element carrying NONE of its
            // `item_one_of` keys is incomplete the way a missing item
            // key is (design 26a89f11 — an exhibit with neither `html`
            // nor `file_ref` shows nothing). Carrying two is the
            // standing refusal below, judged at every write.
            if let Some(items) = obj.get(&field.name).and_then(|v| v.as_array())
                && !field.item_one_of.is_empty()
            {
                for (i, item) in items.iter().enumerate() {
                    if one_of_carried(field, item).is_empty() {
                        errors.push(ValidationError {
                            field: format!("{}[{i}]", field.name),
                            message: format!(
                                "element {i} of '{}' carries none of {} — it must carry exactly one",
                                field.name,
                                field.item_one_of.join(", ")
                            ),
                        });
                    }
                }
            }
            // COVERAGE: every anchor of the covered field has an element
            // here with the same anchor. The refusal names the anchors
            // still unanswered, so the reader knows which questions are
            // open rather than only that some are.
            if let Some(covered) = &field.covers {
                let wanted: Vec<&str> = obj
                    .get(covered.as_str())
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(|q| q.get("anchor").and_then(|a| a.as_str()))
                    .collect();
                let have: Vec<&str> = obj
                    .get(&field.name)
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(|r| r.get("anchor").and_then(|a| a.as_str()))
                    .collect();
                let missing: Vec<&str> = wanted
                    .iter()
                    .copied()
                    .filter(|a| !have.contains(a))
                    .collect();
                if !missing.is_empty() {
                    errors.push(ValidationError {
                        field: field.name.clone(),
                        message: format!(
                            "'{}' must cover every anchor of '{covered}'; unanswered: {}",
                            field.name,
                            missing.join(", ")
                        ),
                    });
                }
            }
        }
        // STANDING refusals — the ones that hold at every write, not
        // only at done — are part of the completion contract too, so a
        // packet that reached review around the merge door is refused
        // here rather than carried into the record.
        errors.extend(Self::standing_refusals(fields, metadata, |_| true));
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    /// The refusals that hold at EVERY write, not only at done (design
    /// 26a89f11, exhibits): an `anchor` repeated within one field, a
    /// string over the field's `item_value_max_bytes`, a `binds`
    /// element naming an anchor the bound field does not carry, and an
    /// element carrying more than one of its `item_one_of` keys.
    ///
    /// Required-at-done is the rule for what the WORK must produce; these
    /// are the rule for what a record may never say, so the step merge
    /// door judges them as the write lands, where the writer is still on
    /// the line. `touched` names the keys the write carries: a field is
    /// judged when it is touched or when it binds a field that is, so a
    /// reviewer saving `resolutions` is never refused over an exhibit an
    /// author wrote. Presence, `item_keys` and `covers` are NOT judged
    /// here — a half-answered review is a legitimate state between writes.
    pub fn standing_refusals(
        fields: &[boss_core::job::StepField],
        metadata: &serde_json::Value,
        touched: impl Fn(&str) -> bool,
    ) -> Vec<ValidationError> {
        let items = |name: &str| -> Vec<&serde_json::Value> {
            metadata
                .get(name)
                .and_then(|v| v.as_array())
                .map(|a| a.iter().collect())
                .unwrap_or_default()
        };
        let anchor = |item: &serde_json::Value| -> Option<String> {
            item.get("anchor")
                .and_then(|a| a.as_str())
                .map(str::to_string)
        };
        let mut errors = Vec::new();
        for field in fields
            .iter()
            .filter(|f| touched(&f.name) || f.binds.as_deref().is_some_and(&touched))
        {
            let elements = items(&field.name);
            // AN ANCHOR IS AN IDENTIFIER. `covers` and `binds` both read
            // elements by it, and a repeat makes either ambiguous.
            if field.item_keys.iter().any(|k| k == "anchor") {
                let mut seen: Vec<String> = Vec::new();
                let mut repeated: Vec<String> = Vec::new();
                for a in elements.iter().filter_map(|i| anchor(i)) {
                    if seen.contains(&a) {
                        if !repeated.contains(&a) {
                            repeated.push(a);
                        }
                    } else {
                        seen.push(a);
                    }
                }
                if !repeated.is_empty() {
                    errors.push(ValidationError {
                        field: field.name.clone(),
                        message: format!(
                            "'{}' carries a repeated anchor: {} — an anchor names one element",
                            field.name,
                            repeated.join(", ")
                        ),
                    });
                }
            }
            // TWO OF A ONE-OF is a record saying two things about one
            // element — an exhibit with both inline `html` and a
            // `file_ref` leaves every reader to guess which was reviewed.
            if !field.item_one_of.is_empty() {
                for (i, item) in elements.iter().enumerate() {
                    let carried = one_of_carried(field, item);
                    if carried.len() > 1 {
                        errors.push(ValidationError {
                            field: format!("{}[{i}]", field.name),
                            message: format!(
                                "'{}' element {i} carries {} — it may carry exactly one of {}",
                                field.name,
                                carried.join(" and "),
                                field.item_one_of.join(", ")
                            ),
                        });
                    }
                }
            }
            if let Some(max) = field.item_value_max_bytes {
                for (i, item) in elements.iter().enumerate() {
                    for (key, value) in item.as_object().into_iter().flatten() {
                        let Some(s) = value.as_str() else { continue };
                        if s.len() as u64 > max {
                            errors.push(ValidationError {
                                field: format!("{}[{i}].{key}", field.name),
                                message: format!(
                                    "'{}' element {i} carries {} bytes in '{key}', over the \
                                     {max}-byte inline bound this field declares",
                                    field.name,
                                    s.len()
                                ),
                            });
                        }
                    }
                }
            }
            if let Some(bound) = &field.binds {
                let carried: Vec<String> = items(bound).iter().filter_map(|i| anchor(i)).collect();
                for (i, item) in elements.iter().enumerate() {
                    let Some(binding) = item.get(bound.as_str()) else {
                        continue;
                    };
                    let path = format!("{}[{i}].{bound}", field.name);
                    let Some(list) = binding.as_array() else {
                        errors.push(ValidationError {
                            field: path,
                            message: format!(
                                "'{}' element {i} binds '{bound}' with something other than a \
                                 list of anchors",
                                field.name
                            ),
                        });
                        continue;
                    };
                    let unknown: Vec<String> = list
                        .iter()
                        .map(|a| {
                            a.as_str()
                                .map(str::to_string)
                                .unwrap_or_else(|| a.to_string())
                        })
                        .filter(|a| !carried.contains(a))
                        .collect();
                    if !unknown.is_empty() {
                        errors.push(ValidationError {
                            field: path,
                            message: format!(
                                "'{}' element {i} binds {} that '{bound}' does not carry: {}",
                                field.name,
                                if unknown.len() == 1 {
                                    "an anchor"
                                } else {
                                    "anchors"
                                },
                                unknown
                                    .iter()
                                    .map(|a| format!("'{a}'"))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ),
                        });
                    }
                }
            }
        }
        errors
    }

    /// The values a step of `kind` may never hold, found in the fields
    /// of `metadata` that `touched` names (backlog e9e1bdcb). Every door
    /// that writes step metadata asks this before it stores anything:
    /// a pasted credential refused only at done is already on the step
    /// and in an event.
    ///
    /// The refusal names the field and the shape, never the text: it is
    /// answered to the caller and kept on the refusal row.
    pub fn refused_values(
        &self,
        kind: &str,
        metadata: &serde_json::Value,
        touched: impl Fn(&str) -> bool,
    ) -> Vec<ValidationError> {
        let Some(step_type) = self.types.get(kind) else {
            return Vec::new();
        };
        step_type
            .fields
            .iter()
            .filter(|field| touched(field.name))
            .filter_map(|field| match field.refuses? {
                RefusedValue::CredentialValue => {
                    crate::credential_shape::credential_shape(metadata.get(field.name)?)
                        .map(|shape| credential_refusal(field.name, shape))
                }
            })
            .collect()
    }

    /// Why a correction of `field` on this step may not be appended, when
    /// the field is one that never holds a credential value (backlog
    /// e9e1bdcb). `texts` are the correction's own words. A correction
    /// quotes what the field reads, so a step that already holds such a
    /// value takes none: the quote would be a second copy, whole or in
    /// part.
    pub fn refused_correction(
        &self,
        kind: &str,
        field: &str,
        metadata: &serde_json::Value,
        texts: &[&str],
    ) -> Option<ValidationError> {
        let declared = self
            .types
            .get(kind)?
            .fields
            .iter()
            .find(|f| f.name == field)?;
        match declared.refuses? {
            RefusedValue::CredentialValue => metadata
                .get(field)
                .and_then(crate::credential_shape::credential_shape)
                .or_else(|| crate::credential_shape::credential_shape(&serde_json::json!(texts)))
                .map(|shape| credential_refusal(field, shape)),
        }
    }

    pub fn validate_metadata(
        &self,
        kind: &str,
        metadata: &serde_json::Value,
    ) -> Result<(), Vec<ValidationError>> {
        let Some(step_type) = self.types.get(kind) else {
            // Unknown kind — permissive, accept anything
            return Ok(());
        };

        let obj = match metadata.as_object() {
            Some(o) => o,
            None => {
                return Err(vec![ValidationError {
                    field: "(root)".into(),
                    message: "metadata must be a JSON object".into(),
                }]);
            }
        };

        let mut errors = Vec::new();

        for field in &step_type.fields {
            if field.required && !obj.contains_key(field.name) {
                errors.push(ValidationError {
                    field: field.name.to_string(),
                    message: format!("required field '{}' is missing", field.name),
                });
            }

            if let Some(value) = obj.get(field.name)
                && let Err(e) = validate_field_type(field.name, field.field_type, value)
            {
                errors.push(e);
            }
        }
        errors.extend(self.refused_values(kind, metadata, |_| true));

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

/// The one wording of a credential refusal. `shape` is one of
/// [`crate::credential_shape`]'s phrases, so no text from the caller is in it.
fn credential_refusal(field: &str, shape: &str) -> ValidationError {
    ValidationError {
        field: field.to_string(),
        message: format!(
            "this looks like a credential value ({shape}), and a record never holds one. \
             Give the credential's name or its numeric id at the issuer, or leave the field \
             out. The text is not repeated here"
        ),
    }
}

/// Which of `field.item_one_of` an element carries, as a non-empty
/// string — the presence rule `item_keys` uses, so a blank or null value
/// is not a choice made.
fn one_of_carried<'a>(
    field: &'a boss_core::job::StepField,
    item: &serde_json::Value,
) -> Vec<&'a str> {
    field
        .item_one_of
        .iter()
        .filter(|k| {
            item.get(k.as_str())
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty())
        })
        .map(String::as_str)
        .collect()
}

/// The field types [`validate_field_type`] knows by name. Anything else
/// must be an enum — see [`field_type_problem`].
pub const BUILTIN_FIELD_TYPES: &[&str] = &[
    "string",
    "number",
    "integer",
    "boolean",
    "array",
    "object",
    "date",
    "date-time",
    "uri",
    // Opt in without changing the existing string contract or its bytes.
    "non-empty-string",
];

/// Why `spec` is not a field type a value can be checked against, or
/// `None` when it is: one of [`BUILTIN_FIELD_TYPES`], or an enum of two
/// or more non-empty values separated by `|`.
///
/// ONE GRAMMAR, THREE READERS (backlog fcae2bfa): the completion
/// validator below, the publish lint (`workflow_lint`, which refuses
/// the row) and the step-type bundle's pin all ask this, so what a row
/// may declare and what the validator can run cannot disagree. Until
/// 2026-09-26 an enum was "contains a pipe" and everything else fell
/// through to accept, so a single-token type — emergency-merge v1's
/// `receipt_verdict = "green"` — accepted any value at all.
pub fn field_type_problem(spec: &str) -> Option<String> {
    if BUILTIN_FIELD_TYPES.contains(&spec) {
        return None;
    }
    if spec.contains('|') && spec.split('|').all(|v| !v.is_empty()) {
        return None;
    }
    Some(format!(
        "'{spec}' is not a field type: declare one of {} or an enum of two or more \
         non-empty values separated by '|' (e.g. 'green|failed')",
        BUILTIN_FIELD_TYPES.join(", ")
    ))
}

/// Whether `s` is a real calendar date spelled exactly YYYY-MM-DD. The
/// parse refuses 2026-02-30; the round trip refuses what the parse
/// forgives (a sign, a missing zero, a year that is not four digits).
fn is_calendar_date(s: &str) -> bool {
    s.len() == 10
        && chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok_and(|d| d.to_string() == s)
}

pub(crate) fn validate_field_type(
    name: &str,
    expected: &str,
    value: &serde_json::Value,
) -> Result<(), ValidationError> {
    let ok = match expected {
        "string" => value.is_string(),
        "non-empty-string" => value.as_str().is_some_and(|s| !s.trim().is_empty()),
        "number" => value.is_number(),
        "integer" => value.is_i64() || value.is_u64(),
        "boolean" => value.is_boolean(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        // Any ten bytes until 2026-11-30 (backlog e46bd3e4): 11/10/2026
        // completed the step, and the fact dated by it posted nothing.
        // Quoted short, because a refusal is stored.
        "date" => match value.as_str() {
            Some(s) if !is_calendar_date(s) => {
                return Err(ValidationError {
                    field: name.to_string(),
                    message: format!(
                        "'{}' is not a calendar date; write a real one as YYYY-MM-DD, \
                         for example 2026-11-10",
                        s.chars().take(40).collect::<String>()
                    ),
                });
            }
            other => other.is_some(),
        },
        "date-time" => value.as_str().is_some_and(|s| s.len() >= 19),
        "uri" => value.is_string(),
        // Enum types (pipe-separated values). The refusal names the
        // offending value and the whole set, because the caller who
        // sent `verdict = "__probe__"` needs to know what would have
        // been accepted, not only that a string was the wrong string.
        s if field_type_problem(s).is_none() => {
            let allowed: Vec<&str> = s.split('|').collect();
            return match value.as_str() {
                Some(v) if allowed.contains(&v) => Ok(()),
                Some(v) => Err(ValidationError {
                    field: name.to_string(),
                    message: format!(
                        "'{v}' is not one of the allowed values [{}]",
                        allowed.join(", ")
                    ),
                }),
                None => Err(ValidationError {
                    field: name.to_string(),
                    message: format!(
                        "expected one of [{}], got {}",
                        allowed.join(", "),
                        value_type_name(value)
                    ),
                }),
            };
        }
        // An unknown type spec refuses every value: a check that cannot
        // be run is not a pass (backlog fcae2bfa). The publish lint
        // refuses such a row, so this arm is reached only by one that
        // predates it.
        unknown => {
            return Err(ValidationError {
                field: name.to_string(),
                message: field_type_problem(unknown).unwrap_or_default(),
            });
        }
    };

    if ok {
        Ok(())
    } else {
        Err(ValidationError {
            field: name.to_string(),
            message: format!("expected type '{expected}', got {}", value_type_name(value)),
        })
    }
}

fn value_type_name(v: &serde_json::Value) -> &'static str {
    match v {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

// ---------------------------------------------------------------------------
// TOML loader — the v1 alphabet ships as data
// ---------------------------------------------------------------------------
//
// The catalog itself lives in `seeds/step_types.toml`. At first
// call, `all_v1_types()` parses that file via `LoadedStepType` (a
// private serde mirror of `StepType` with owned `String` fields),
// converts each row into a `StepType` by leaking its strings to
// `'static`, and caches the result in a `OnceLock<Vec<StepType>>`.
//
// The leak is one-time per process (one tiny `Box`-leak per
// distinct string), the OnceLock guarantees we only do it once,
// and the public `StepType` API stays exactly as it was — every
// caller still gets `&'static str` slices it can compare against
// string literals. Same shape D2 (`boss-ml`) used for
// `phase_two_models.toml`.

const STEP_TYPES_TOML: &str = include_str!("../seeds/step_types.toml");

#[derive(Debug, Deserialize)]
struct StepTypesToml {
    step_type: Vec<LoadedStepType>,
}

#[derive(Debug, Deserialize)]
struct LoadedStepType {
    kind: String,
    label: String,
    category: StepCategory,
    ux: StepUx,
    version: u32,
    description: String,
    #[serde(default)]
    fields: Vec<LoadedFieldSpec>,
    #[serde(default)]
    typical_duration_hours: Option<f64>,
    typical_duration_jitter: f64,
    #[serde(default)]
    required_roles: Vec<String>,
    #[serde(default)]
    block_probability: f64,
    #[serde(default)]
    completion: Completion,
    #[serde(default)]
    conditional_completion: ConditionalCompletion,
    #[serde(default = "default_surface")]
    surface: String,
    #[serde(default)]
    sign_offs_required: Vec<String>,
    #[serde(default)]
    decision_shaped: bool,
}

fn default_surface() -> String {
    "generic".to_string()
}

/// Strict, because a misspelt `refuses` read loosely is a field that
/// refuses nothing and says so nowhere.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LoadedFieldSpec {
    name: String,
    field_type: String,
    required: bool,
    description: String,
    #[serde(default)]
    refuses: Option<RefusedValue>,
}

impl LoadedFieldSpec {
    fn into_field_spec(self) -> FieldSpec {
        FieldSpec {
            name: String::leak(self.name),
            field_type: String::leak(self.field_type),
            required: self.required,
            description: String::leak(self.description),
            refuses: self.refuses,
        }
    }
}

impl LoadedStepType {
    fn into_step_type(self) -> StepType {
        let roles: Vec<&'static str> = self
            .required_roles
            .into_iter()
            .map(|r| -> &'static str { String::leak(r) })
            .collect();
        StepType {
            kind: String::leak(self.kind),
            label: String::leak(self.label),
            category: self.category,
            ux: self.ux,
            version: self.version,
            description: String::leak(self.description),
            fields: self
                .fields
                .into_iter()
                .map(LoadedFieldSpec::into_field_spec)
                .collect(),
            typical_duration_hours: self.typical_duration_hours,
            typical_duration_jitter: self.typical_duration_jitter,
            required_roles: Vec::leak(roles),
            block_probability: self.block_probability,
            completion: self.completion,
            conditional_completion: self.conditional_completion,
            assurance_floor: Default::default(),
            surface: String::leak(self.surface),
            sign_offs_required: Vec::leak(
                self.sign_offs_required
                    .into_iter()
                    .map(|r| -> &'static str { String::leak(r) })
                    .collect::<Vec<_>>(),
            ),
            decision_shaped: self.decision_shaped,
        }
    }
}

// ---------------------------------------------------------------------------
// V1 type definitions
// ---------------------------------------------------------------------------
//
// Two tiers ship in v1:
//
// 1. **Core (state-machine OS)** — kinds with no side-effect
//    dispatch. Generic transitions, coordination gates, acknowledgment-
//    style data templates. Any tenant (company, research lab, robot
//    robot pool) can use these without deploying module-tier services.
//    Returned by [`core_v1_types`] / `StepRegistry::core_v1()`.
//
// 2. **Company modeling** — kinds whose completion fires a side
//    effect into a module-tier service (commerce.invoice.issue,
//    ledger.payroll.run.submit, inventory.parts.consume,
//    people.hire, …). Deploying these without the matching service
//    means the step completes but the downstream projection is
//    missing. Returned by [`company_modeling_v1_types`].
//
// [`all_v1_types`] composes both tiers — that's what
// `StepRegistry::v1()` ships and what every existing tenant
// expects. The split exists so a non-company tenant can opt out
// of company verbs without forking core (`StepRegistry::core_v1()`).
//
// The partition criterion lives in infra/dispatcher/rules/ now —
// a step kind is "company-modeling" if any rule's `on_event` matches
// `step.done.<kind>`. step_types.toml is pure schema declaration.

/// State-machine-shape kinds — same set every tenant ships today,
/// independent of dispatcher rule coverage.
pub fn core_v1_types() -> Vec<StepType> {
    all_v1_types()
}

/// Company-modeling kinds. Currently empty — the core/module-tier
/// partition isn't modeled at the StepType level. It would return a
/// non-empty set only if a Workflow-level "needs module tier"
/// predicate were introduced.
pub fn company_modeling_v1_types() -> Vec<StepType> {
    Vec::new()
}

fn all_v1_types() -> Vec<StepType> {
    static CACHE: OnceLock<Vec<StepType>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let parsed: StepTypesToml = toml::from_str(STEP_TYPES_TOML)
                .expect("step_types.toml ships with the crate; parse should never fail");
            parsed
                .step_type
                .into_iter()
                .map(LoadedStepType::into_step_type)
                .collect()
        })
        .clone()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_has_43_types() {
        // Test name predates the count bumps; leaving the name alone
        // keeps blame-diff churn down. Count is just "length of
        // seeded types", not any load-bearing invariant. 48 since
        // `credential-rotation` (the rotation packet's dedicated scope
        // kind, so the credential broker's rule can target
        // `step.done.credential-rotation` instead of firing on every
        // `task` — the same reasoning as `gate-verdict` before it).
        // 47 since `marketing-launch` retired with the launch calendar
        // (design 2ea444f5, backlog a8991c86). 45 since
        // `marketing-brief` and `marketing-attribution` followed it: no
        // active Workflow and no in-flight step used either (car 8). 46
        // since `credential-delivery` (design 1c90d183: an off-host
        // credential's host records delivery before the broker revokes).
        // 47 with ledger-period-write: period mutations run on reviewed
        // packet steps instead of direct buttons on the Finance page.
        // 48 with `at-station`: a protocol step that names only a station
        // and resumes on its frame's return (backlog 074cb7c8).
        let reg = StepRegistry::v1();
        assert_eq!(reg.all().len(), 48);
    }

    #[test]
    fn a_period_write_is_work_and_never_an_automatic_receipt() {
        let registry = StepRegistry::v1();
        let write = registry.get("ledger-period-write").unwrap();
        let plugins = crate::seed_loader::load_step_plugins(
            boss_testing::repo_root().join("infra/platform/step-plugins/ledger-period-write.toml"),
        )
        .unwrap();
        assert_eq!(plugins.len(), 1);
        assert_eq!(
            plugins[0].kind, write.kind,
            "the alphabet and published surface must name the same kind"
        );
        assert!(
            !write.decision_shaped,
            "the preceding approval owns the decision"
        );
        assert!(
            !write.is_marker(),
            "readiness alone must not finish a financial write"
        );
        assert!(!write.completes_itself_when_ready());
    }

    /// The reason `credential-delivery` is shaped the way it is (design
    /// 1c90d183). The forge host's deposit completes it through the API
    /// with the last eight it installed, and the broker's second rule
    /// fires on `step.done.credential-delivery` to revoke. Three
    /// properties keep that true, and a count cannot see any of them:
    /// registered and NOT decision-shaped (an unknown or decision kind
    /// is nominated to a human queue), no roles (never assigned to a
    /// person), and no duration — the dispatcher auto-completes a kind
    /// with no roles and a duration of zero the moment it goes ready,
    /// which would record a delivery nobody made and fire the revoke
    /// on it (the `gate-verdict` note in step_types.toml).
    #[test]
    fn a_delivery_record_is_the_hosts_to_make_and_nobody_elses() {
        let reg = StepRegistry::v1();
        let d = reg
            .get("credential-delivery")
            .expect("credential-delivery registered");
        assert!(!d.decision_shaped, "a host's record, not a verdict");
        assert!(d.required_roles.is_empty(), "never assigned to a person");
        assert_eq!(
            d.typical_duration_hours, None,
            "a zero duration would let the dispatcher complete it empty"
        );
        // The evidence names the installed value by its fingerprint,
        // and the kind requires neither identifier: the unversioned
        // bundle may only loosen (steptype-bundle-ratchet.sh), so the
        // versioned rotate-a-credential row requires the fingerprint
        // (platform_bundle_rotate_a_credential.rs), and the last eight
        // is no longer required anywhere new, so its writers can stop
        // (backlog 0d9a9b86 car 2, design c55a1862).
        let evidence = d
            .fields
            .iter()
            .find(|f| f.name == "delivered_fingerprint")
            .expect("the kind declares the fingerprint evidence field");
        assert!(
            !evidence.required,
            "the versioned row requires it, not the bundle"
        );
        assert!(
            d.fields
                .iter()
                .filter(|f| f.name == "delivered_last_eight")
                .all(|f| !f.required),
            "the last eight is never required by the kind"
        );
    }

    /// Every field that names the old token refuses its value, as data
    /// (backlog e9e1bdcb), the retiring one for as long as it is declared.
    #[test]
    fn the_fields_that_name_an_old_token_declare_that_they_refuse_its_value() {
        let registry = StepRegistry::v1();
        let naming: Vec<&FieldSpec> = registry
            .get("credential-rotation")
            .expect("the rotation kind is registered")
            .fields
            .iter()
            .filter(|field| field.name.starts_with("old_token"))
            .collect();
        assert!(naming.iter().any(|field| field.name == "old_token"));
        for field in naming {
            assert_eq!(
                field.refuses,
                Some(RefusedValue::CredentialValue),
                "{}",
                field.name
            );
        }
    }

    /// The reason `scope-declaration` is registered at all.
    ///
    /// The dispatcher decides DECIDES vs EXECUTES from this registry
    /// and defaults an UNKNOWN kind to decision-shaped
    /// (dispatcher.rs, `unwrap_or(true)`). So leaving this kind
    /// unregistered is not neutral: the moment ship-a-change points
    /// its `scope` step at it, every new car's boundary step becomes a
    /// "decision", gets nominated to the single human holder of
    /// `platform-admin`, and lands in that person's queue — moments
    /// before `boss park` fills it anyway.
    ///
    /// A count assertion cannot catch that. This pins the property the
    /// entry exists for, so deleting the flag or the block fails here
    /// with the reason rather than as an off-by-one.
    #[test]
    fn declaring_a_boundary_is_work_not_a_verdict() {
        let reg = StepRegistry::v1();
        let scope = reg
            .get("scope-declaration")
            .expect("scope-declaration registered — an unregistered kind reads as a decision");
        assert!(
            !scope.decision_shaped,
            "declaring what a change contains is executable work; marking it \
             decision-shaped routes every car's scope step to a human queue"
        );
    }

    #[test]
    fn every_step_type_carries_sim_affordances() {
        // Sim affordances ship as fields on every StepType — that's
        // the whole point of this lift. The shape-driven simulator
        // walks `reg.all()` and reads each kind's
        // `typical_duration_hours` / `typical_duration_jitter` /
        // `required_roles` to schedule step completions and pick
        // assignees without any per-domain Rust code. This test
        // pins a few representative values so an accidental wipe
        // (e.g. a bulk regex over the registry) shows up as a test
        // failure rather than a silently-zeroed sim.
        let reg = StepRegistry::v1();
        let approval = reg.get("sign-off").expect("sign-off registered");
        assert_eq!(approval.typical_duration_hours, Some(0.5));
        assert!(approval.typical_duration_jitter > 0.0);

        let repair = reg.get("repair").expect("repair registered");
        assert_eq!(repair.typical_duration_hours, Some(8.0));

        let milestone = reg.get("milestone").expect("milestone registered");
        // Milestones are point-in-time markers — instant by design.
        assert_eq!(milestone.typical_duration_hours, Some(0.0));
        assert_eq!(milestone.typical_duration_jitter, 0.0);

        // `task` and `generic` deliberately leave duration `None` —
        // the sim should defer to per-Job metadata, not synthesize
        // a kind-level default.
        let task = reg.get("task").expect("task registered");
        assert_eq!(task.typical_duration_hours, None);
        let generic = reg.get("task").expect("task registered");
        assert_eq!(generic.typical_duration_hours, None);
    }

    #[test]
    fn every_platform_jobkind_step_has_a_defined_step_type() {
        // Invariant I-3: the alphabet is closed; programs are open.
        // Every step kind referenced by a platform-shipped Workflow
        // must be defined in the StepType registry — otherwise the
        // step exists on the Job without a metadata validator,
        // which silently fails the "required at done" contract.
        //
        // Tenant-specific kinds live in per-tenant TOMLs, linted at
        // load time by the seed_loader test.
        //
        // Reads the bundle as well as the roster since 2026-09-11
        // (`seedable_platform_workflows()` is the union). The roster is
        // empty now that every platform protocol is a file, and this
        // loop over it would have kept passing while ranging over
        // nothing — the quietest way for a closed-alphabet invariant to
        // stop being held.
        //
        // POINTING IT AT THE REAL SET FOUND ONE EXCEPTION IMMEDIATELY,
        // and it is a deliberate one. `correct-the-record`'s review step
        // declares `correction-verdict` precisely because a StepPlugin
        // registers BY KIND and the SPA mounts by kind: registering the
        // corrections UX against `task` would hijack every task step in
        // the system. The concern this invariant is about does not apply
        // to it — the validator it would lose is the kind bundle's, and
        // its completion contract is authored inline as the step's own
        // `fields`, which ARE enforced at done. `StepRegistry` is
        // permissive for unknown kinds by design, and the dispatcher's
        // `executor_for` already treats an unknown kind as
        // decision-shaped so the verdict still reaches a person.
        //
        // An attestation-only plugin may instead declare human_only:
        // its presence-checked completion is the record (incident-review).
        // The active plugin bundle is the authority for plugin-only kinds.
        // A separate exemption list would make every new data-owned surface
        // change core again. Its completion contract stays on the Workflow.
        let plugins = crate::seed_loader::load_step_plugins(
            crate::step_plugin_seed::platform_step_plugins_path(),
        )
        .expect("the platform step-plugin bundle parses");
        let plugin_kinds: std::collections::HashSet<&str> =
            plugins.iter().map(|plugin| plugin.kind.as_str()).collect();

        let reg = StepRegistry::v1();
        let defined: std::collections::HashSet<&str> = reg.all().iter().map(|t| t.kind).collect();

        let specs = crate::registry::seedable_platform_workflows();
        assert!(!specs.is_empty(), "an empty set would prove nothing");
        let mut missing: Vec<(String, String)> = Vec::new();
        for spec in &specs {
            for step in &spec.steps {
                if defined.contains(step.kind.as_str()) {
                    continue;
                }
                if plugin_kinds.contains(step.kind.as_str()) {
                    assert!(
                        !step.fields.is_empty()
                            || step
                                .metadata_defaults
                                .get("human_only")
                                .and_then(serde_json::Value::as_bool)
                                == Some(true),
                        "{} / {}: a plugin-only kind needs inline completion fields or a human attestation",
                        spec.kind,
                        step.title
                    );
                    continue;
                }
                missing.push((spec.kind.clone(), step.kind.clone()));
            }
        }
        assert!(
            missing.is_empty(),
            "platform Workflows reference undefined StepType kinds: {missing:?} — define \
             each in StepRegistry::v1(), or, if it exists only to mount a StepPlugin whose \
             contract is the step's own `fields`, declare its row in the platform plugin bundle"
        );
    }

    #[test]
    fn all_kinds_are_unique() {
        let reg = StepRegistry::v1();
        let kinds: Vec<&str> = reg.all().iter().map(|t| t.kind).collect();
        // Uniqueness is satisfied by the empty set, so the alphabet has
        // to state a floor or this test is about nothing.
        boss_testing::assert_roster_floor!(kinds, 30, "the StepType alphabet (48 on 2026-09-11)");
        let mut deduped = kinds.clone();
        deduped.sort();
        deduped.dedup();
        assert_eq!(kinds.len(), deduped.len());
    }

    #[test]
    fn generic_accepts_anything() {
        let reg = StepRegistry::v1();
        let meta = serde_json::json!({"whatever": true, "count": 42});
        assert!(reg.validate_metadata("task", &meta).is_ok());
    }

    #[test]
    fn unknown_kind_is_permissive() {
        let reg = StepRegistry::v1();
        let meta = serde_json::json!({"foo": "bar"});
        assert!(reg.validate_metadata("totally-custom", &meta).is_ok());
    }

    #[test]
    fn approval_accepts_valid_metadata() {
        let reg = StepRegistry::v1();
        let meta = serde_json::json!({
            "decision": "approved",
            "comment": "Looks good"
        });
        assert!(reg.validate_metadata("sign-off", &meta).is_ok());
    }

    #[test]
    fn approval_rejects_bad_decision_enum() {
        let reg = StepRegistry::v1();
        let meta = serde_json::json!({"decision": "maybe"});
        let err = reg.validate_metadata("sign-off", &meta).unwrap_err();
        assert!(err.iter().any(|e| e.field == "decision"));
    }

    /// Backlog e46bd3e4: the check was ten bytes of anything, so each of
    /// the ten-byte values below completed a step.
    #[test]
    fn a_date_is_a_real_calendar_date_written_yyyy_mm_dd() {
        for real in ["2026-11-10", "2024-02-29", "0001-01-01", "9999-12-31"] {
            let held = validate_field_type("received_on", "date", &serde_json::json!(real));
            assert!(held.is_ok(), "{real}: {held:?}");
        }
        for not in [
            "11/10/2026",
            "2026-02-30",
            "2026-02-29",
            "2026-13-01",
            "2026-1-010",
            "2026-11-1 ",
            " 2026-11-1",
            "+2026-11-1",
            "-999-01-01",
            "10/11/2026",
            "2026/11/10",
            "\u{0662}\u{0660}\u{0662}\u{0666}-1",
            "",
            "2026-11",
            "2026-11-10T00:00:00Z",
        ] {
            let err = validate_field_type("received_on", "date", &serde_json::json!(not))
                .expect_err(not)
                .to_string();
            assert!(
                err.starts_with("received_on: ") && err.contains(not) && err.contains("YYYY-MM-DD"),
                "the refusal names the field, the value and the form: {err}"
            );
        }
        let err = validate_field_type("received_on", "date", &serde_json::json!(20261110))
            .unwrap_err()
            .to_string();
        assert!(err.contains("expected type 'date', got number"), "{err}");
        // A long value is quoted short: the refusal is stored.
        let long = validate_field_type("received_on", "date", &serde_json::json!("x".repeat(9000)))
            .unwrap_err()
            .to_string();
        assert!(long.len() < 300, "{} bytes", long.len());
    }

    #[test]
    fn handoff_requires_from_and_to() {
        let reg = StepRegistry::v1();
        let meta = serde_json::json!({"from_id": "team-a"});
        let err = reg.validate_metadata("handoff", &meta).unwrap_err();
        assert!(err.iter().any(|e| e.field == "to_id"));
    }

    #[test]
    fn handoff_passes_with_required_fields() {
        let reg = StepRegistry::v1();
        let meta = serde_json::json!({"from_id": "team-a", "to_id": "team-b"});
        assert!(reg.validate_metadata("handoff", &meta).is_ok());
    }

    #[test]
    fn repair_accepts_full_metadata() {
        let reg = StepRegistry::v1();
        let meta = serde_json::json!({
            "asset_id": "SYS-00012345",
            "labor_hours": 3.5,
            "parts_consumed": [{"sku": "PRT-001", "qty": 2}],
            "work_notes": "Replaced cooling module",
            "photos": ["https://example.com/photo1.jpg"]
        });
        assert!(reg.validate_metadata("repair", &meta).is_ok());
    }

    #[test]
    fn billing_requires_account_and_amount() {
        let reg = StepRegistry::v1();
        let meta = serde_json::json!({"account_id": "P-001"});
        let err = reg.validate_metadata("billing", &meta).unwrap_err();
        assert!(err.iter().any(|e| e.field == "amount_cents"));
        assert!(err.iter().any(|e| e.field == "currency"));
    }

    /// The completion contract of a design-review step, read from the
    /// platform bundle: the union of the `answer-question` bundle's
    /// fields and the step's own authored fields — exactly what
    /// `PUT /api/jobs/{id}/steps/{step_id}` checks at `completed`.
    fn design_review_contract(workflow: &str) -> Vec<boss_core::job::StepField> {
        crate::seed_loader::load_workflows(crate::registry::platform_bundle_path())
            .expect("the platform Workflow bundle parses")
            .into_iter()
            .find(|w| w.kind == workflow)
            .unwrap_or_else(|| panic!("the bundle carries {workflow}"))
            .steps
            .into_iter()
            .find(|s| s.title == "design-review")
            .unwrap_or_else(|| panic!("{workflow} has a design-review step"))
            .fields
    }

    fn complete_design_review(
        workflow: &str,
        meta: &serde_json::Value,
    ) -> Result<(), Vec<ValidationError>> {
        let reg = StepRegistry::v1();
        reg.validate_metadata("answer-question", meta)
            .and_then(|()| {
                StepRegistry::validate_authored_fields(&design_review_contract(workflow), meta)
            })
    }

    /// The live defect (backlog item cb9661fe, defect 2). backlog-item's
    /// and user-feedback's design-review steps are `answer-question`
    /// steps that authored no fields of their own, so only the kind
    /// bundle applied at completion — and the bundle declares `verdict`
    /// as a bare `string` with the vocabulary living in its description.
    /// A PUT completing the step with `verdict = "__probe__"` returned
    /// 204 (a305385b). The bundle cannot be tightened (it is unversioned
    /// — steptype-bundle-ratchet), so the vocabulary is authored on the
    /// workflow steps, the versioned path `approval` already uses, and
    /// the refusal names the field, the offending value, and the set.
    #[test]
    fn a_design_review_verdict_outside_its_set_is_refused() {
        for workflow in ["backlog-item", "user-feedback"] {
            let meta = serde_json::json!({"verdict": "__probe__", "answer": "a placeholder"});
            let err = match complete_design_review(workflow, &meta) {
                Err(err) => err,
                Ok(()) => panic!("{workflow} accepted __probe__"),
            };
            let e = err
                .iter()
                .find(|e| e.field == "verdict")
                .expect("the refusal names the field");
            for needle in ["'__probe__'", "approved", "declined", "answered"] {
                assert!(
                    e.message.contains(needle),
                    "{workflow}: the refusal names the value and the allowed set: {}",
                    e.message
                );
            }
        }
    }

    #[test]
    fn a_design_review_verdict_in_its_set_is_accepted() {
        for workflow in ["backlog-item", "user-feedback"] {
            for v in ["approved", "declined", "answered"] {
                let meta = serde_json::json!({"verdict": v, "answer": "why"});
                assert!(
                    complete_design_review(workflow, &meta).is_ok(),
                    "{workflow}: {v} is in the set"
                );
            }
        }
    }

    /// `answer` is free text; the enum check must not leak onto a plain
    /// `string` field beside the enum.
    #[test]
    fn a_non_enum_string_field_beside_an_enum_is_untouched() {
        let meta = serde_json::json!({"verdict": "approved", "answer": "__probe__"});
        assert!(complete_design_review("backlog-item", &meta).is_ok());
    }

    /// The draft-design shape of design 5415496a Q1: `design_id` is
    /// required, except when the sibling `disposition` names `stale` or
    /// `decline`. `with` builds the version that declares the exception;
    /// `without` the older version that does not.
    fn draft_fields(with_exception: bool) -> Vec<boss_core::job::StepField> {
        vec![
            boss_core::job::StepField {
                required: true,
                optional_when: with_exception.then(|| boss_core::job::OptionalWhen {
                    field: "disposition".into(),
                    values: vec!["stale".into(), "decline".into()],
                }),
                ..boss_core::job::StepField::new("design_id", "string")
            },
            boss_core::job::StepField::new("disposition", "duplicate|filed|recorded|stale|decline"),
        ]
    }

    /// A DECLARED sibling value lifts the requirement, and only it.
    #[test]
    fn a_declared_sibling_value_lifts_the_requirement() {
        let fields = draft_fields(true);
        for value in ["stale", "decline"] {
            let meta = serde_json::json!({ "disposition": value });
            assert!(
                StepRegistry::validate_authored_fields(&fields, &meta).is_ok(),
                "{value}: a declared exception completes with no design_id"
            );
        }
        // A design_id beside a declared value is still fine: the
        // exception makes the field optional, not forbidden.
        let meta = serde_json::json!({ "disposition": "stale", "design_id": "d" });
        assert!(StepRegistry::validate_authored_fields(&fields, &meta).is_ok());
    }

    /// Every other shape still owes the field: an absent sibling (what
    /// an ordinary draft writes), each undeclared member of the enum, a
    /// value outside the enum, and a non-string.
    #[test]
    fn every_undeclared_sibling_value_keeps_the_requirement() {
        let fields = draft_fields(true);
        for meta in [
            serde_json::json!({}),
            serde_json::json!({ "disposition": "filed" }),
            serde_json::json!({ "disposition": "recorded" }),
            serde_json::json!({ "disposition": "duplicate" }),
            serde_json::json!({ "disposition": "Stale" }),
            serde_json::json!({ "disposition": ["stale"] }),
        ] {
            let err = StepRegistry::validate_authored_fields(&fields, &meta).unwrap_err();
            assert!(
                err.iter()
                    .any(|e| e.field == "design_id" && e.message.contains("missing")),
                "{meta}: design_id stays required: {err:?}"
            );
        }
    }

    /// AN OLDER VERSION KEEPS WHAT IT WAS ADMITTED UNDER. Its row carries
    /// no exception, so `stale` without a design_id is refused there —
    /// the exception is the declaring version's, never retroactive.
    #[test]
    fn a_version_without_the_exception_still_requires_the_field() {
        let fields = draft_fields(false);
        for value in ["stale", "decline"] {
            let meta = serde_json::json!({ "disposition": value });
            let err = StepRegistry::validate_authored_fields(&fields, &meta).unwrap_err();
            assert!(
                err.iter().any(|e| e.field == "design_id"),
                "{value}: no exception declared, so design_id is required: {err:?}"
            );
        }
    }

    /// The exception rides the row as data and survives the round trip
    /// the registry stores it through; a misspelt key is refused rather
    /// than read as no exception.
    #[test]
    fn the_exception_round_trips_and_refuses_a_misspelt_key() {
        let fields = draft_fields(true);
        let back: boss_core::job::StepField =
            serde_json::from_value(serde_json::to_value(&fields[0]).unwrap()).unwrap();
        assert_eq!(back, fields[0]);
        let older: boss_core::job::StepField = serde_json::from_value(
            serde_json::json!({"name": "design_id", "field_type": "string", "required": true}),
        )
        .unwrap();
        assert_eq!(
            older.optional_when, None,
            "an older row reads as no exception"
        );
        let misspelt = serde_json::from_value::<boss_core::job::StepField>(serde_json::json!({
            "name": "design_id", "field_type": "string", "required": true,
            "optional_when": { "field": "disposition", "value": ["stale"] },
        }));
        assert!(
            misspelt.is_err(),
            "`value` for `values` is refused, not ignored"
        );
    }

    /// Same contract on a step-authored field: the message carries the
    /// field, the value, and the set, and a non-string says what it got.
    #[test]
    fn an_enum_refusal_names_field_value_and_set() {
        let fields = vec![boss_core::job::StepField {
            required: true,
            filled_by: Default::default(),
            ..boss_core::job::StepField::new("disposition", "verify|design|build")
        }];
        let meta = serde_json::json!({"disposition": "ship"});
        let err = StepRegistry::validate_authored_fields(&fields, &meta).unwrap_err();
        assert_eq!(err.len(), 1);
        assert_eq!(err[0].field, "disposition");
        for needle in ["'ship'", "verify", "design", "build"] {
            assert!(err[0].message.contains(needle), "{}", err[0].message);
        }

        let meta = serde_json::json!({"disposition": 7});
        let err = StepRegistry::validate_authored_fields(&fields, &meta).unwrap_err();
        assert!(
            err[0].message.contains("number"),
            "a non-string on an enum field says what it got: {}",
            err[0].message
        );
    }

    #[test]
    fn shipment_validates_direction_enum() {
        let reg = StepRegistry::v1();
        let meta = serde_json::json!({
            "direction": "sideways",
            "origin": "warehouse",
            "destination": "account"
        });
        let err = reg.validate_metadata("shipment", &meta).unwrap_err();
        assert!(err.iter().any(|e| e.field == "direction"));
    }

    #[test]
    fn shipment_accepts_valid_enums() {
        let reg = StepRegistry::v1();
        let meta = serde_json::json!({
            "direction": "outbound",
            "origin": "Boss Warehouse",
            "destination": "Westside Derm"
        });
        assert!(reg.validate_metadata("shipment", &meta).is_ok());
    }

    #[test]
    fn metadata_must_be_object() {
        let reg = StepRegistry::v1();
        let meta = serde_json::json!("not an object");
        let err = reg.validate_metadata("sign-off", &meta).unwrap_err();
        assert!(err[0].field == "(root)");
    }

    #[test]
    fn each_category_has_at_least_one_type() {
        let reg = StepRegistry::v1();
        let categories: Vec<StepCategory> = reg.all().iter().map(|t| t.category).collect();
        assert!(categories.contains(&StepCategory::Coordination));
        assert!(categories.contains(&StepCategory::Operations));
        assert!(categories.contains(&StepCategory::Commercial));
        assert!(categories.contains(&StepCategory::Logistics));
        assert!(categories.contains(&StepCategory::Admin));
    }

    #[test]
    fn toml_parses_at_compile_time() {
        // Belt-and-suspenders: the `OnceLock` parse in `all_v1_types()`
        // is lazy, so a malformed `step_types.toml` would only surface
        // on the first registry call. This test forces the parse and
        // asserts the kind count so a typo (or an accidental block
        // delete) fails at `cargo test`, not at boot. Same shape as
        // the D2 `boss-ml` toml_parses_at_compile_time guard.
        let v = all_v1_types();
        assert_eq!(
            v.len(),
            48,
            "step_types.toml should have 48 [[step_type]] blocks"
        );
    }

    /// `covers`: an array field's anchors must cover another field's
    /// anchors at done. The design doc's `resolutions` over its
    /// `questions` is the case (0ef658e6: four reviews completed with
    /// zero resolutions against twelve questions).
    #[test]
    fn a_covering_field_must_answer_every_anchor_of_the_field_it_covers() {
        use boss_core::job::{FilledBy, StepField};
        let fields = vec![
            StepField {
                required: true,
                filled_by: FilledBy::Filer,
                item_keys: vec!["anchor".into(), "title".into(), "proposal".into()],
                ..StepField::new("questions", "array")
            },
            StepField {
                required: true,
                item_keys: vec!["anchor".into(), "decision".into()],
                covers: Some("questions".into()),
                ..StepField::new("resolutions", "array")
            },
        ];
        let questions = serde_json::json!([
            {"anchor": "host", "title": "t", "proposal": "p"},
            {"anchor": "credentials", "title": "t", "proposal": "p"},
            {"anchor": "acts", "title": "t", "proposal": "p"},
        ]);
        // Zero resolutions: refused, and the refusal names every anchor.
        let err = StepRegistry::validate_authored_fields(
            &fields,
            &serde_json::json!({ "questions": questions, "resolutions": [] }),
        )
        .unwrap_err();
        let msg = err
            .iter()
            .find(|e| e.field == "resolutions")
            .map(|e| e.message.clone())
            .unwrap_or_default();
        assert!(
            msg.contains("host") && msg.contains("credentials") && msg.contains("acts"),
            "the refusal names the unanswered anchors: {msg}"
        );
        // One answered of three: refused, naming the two left.
        let err = StepRegistry::validate_authored_fields(
            &fields,
            &serde_json::json!({ "questions": questions, "resolutions": [
                {"anchor": "host", "decision": "forge now"}
            ]}),
        )
        .unwrap_err();
        let msg = err
            .iter()
            .find(|e| e.field == "resolutions")
            .unwrap()
            .message
            .clone();
        assert!(
            !msg.contains("host") && msg.contains("credentials") && msg.contains("acts"),
            "{msg}"
        );
        // An element missing its `decision` is a shape miss, named by index.
        let err = StepRegistry::validate_authored_fields(
            &fields,
            &serde_json::json!({ "questions": questions, "resolutions": [
                {"anchor": "host", "decision": "forge now"},
                {"anchor": "credentials", "decision": ""},
                {"anchor": "acts", "decision": "reads now, node-converge bounded"}
            ]}),
        )
        .unwrap_err();
        assert!(
            err.iter().any(|e| e.field == "resolutions[1].decision"),
            "{err:?}"
        );
        // All three answered: ok.
        StepRegistry::validate_authored_fields(
            &fields,
            &serde_json::json!({ "questions": questions, "resolutions": [
                {"anchor": "host", "decision": "forge now"},
                {"anchor": "credentials", "decision": "/etc/boss-ops, root 0600, David places"},
                {"anchor": "acts", "decision": "reads now, node-converge bounded"}
            ]}),
        )
        .unwrap();
    }

    /// The exhibit contract of design 26a89f11, in registry terms:
    /// `questions` BINDS `exhibits`, and `exhibits` bounds each string it
    /// carries, and each exhibit carries its bytes as ONE of `html`
    /// (inline) or `file_ref` (the file store). Built here rather than
    /// read from the bundle so the rules are pinned apart from the one
    /// protocol that uses them today.
    fn exhibit_contract(max: u64) -> Vec<boss_core::job::StepField> {
        use boss_core::job::{FilledBy, StepField};
        vec![
            StepField {
                required: true,
                filled_by: FilledBy::Filer,
                item_keys: vec!["anchor".into(), "title".into(), "proposal".into()],
                binds: Some("exhibits".into()),
                ..StepField::new("questions", "array")
            },
            StepField {
                filled_by: FilledBy::Filer,
                item_keys: vec!["anchor".into(), "title".into()],
                item_value_max_bytes: Some(max),
                item_one_of: vec!["html".into(), "file_ref".into()],
                ..StepField::new("exhibits", "array")
            },
        ]
    }

    fn q(anchor: &str, binds: &[&str]) -> serde_json::Value {
        serde_json::json!({"anchor": anchor, "title": "t", "proposal": "p", "exhibits": binds})
    }

    fn exhibit(anchor: &str, html: &str) -> serde_json::Value {
        serde_json::json!({"anchor": anchor, "title": "a board", "html": html})
    }

    /// A question may bind exhibits by anchor, and a binding to an
    /// anchor the packet does not carry is refused, naming the question
    /// and the missing anchor — a question pointing at nothing.
    #[test]
    fn a_question_binding_an_exhibit_the_packet_lacks_is_refused_by_name() {
        let fields = exhibit_contract(1024);
        let ok = serde_json::json!({
            "questions": [q("Q1", &["E1"]), q("Q2", &[])],
            "exhibits": [exhibit("E1", "<p>palette</p>")],
        });
        assert!(StepRegistry::standing_refusals(&fields, &ok, |_| true).is_empty());

        let bad = serde_json::json!({
            "questions": [q("Q1", &["E1", "E9"])],
            "exhibits": [exhibit("E1", "<p>palette</p>")],
        });
        let errs = StepRegistry::standing_refusals(&fields, &bad, |_| true);
        let e = errs
            .iter()
            .find(|e| e.field == "questions[0].exhibits")
            .unwrap_or_else(|| panic!("the binding is named: {errs:?}"));
        assert!(
            e.message.contains("E9") && !e.message.contains("'E1'"),
            "{}",
            e.message
        );

        // No exhibits at all: every binding is to nothing.
        let none = serde_json::json!({ "questions": [q("Q1", &["E1"])] });
        assert_eq!(
            StepRegistry::standing_refusals(&fields, &none, |_| true).len(),
            1
        );
        // A binding that is not a list of anchors is refused too.
        let shape = serde_json::json!({
            "questions": [{"anchor": "Q1", "title": "t", "proposal": "p", "exhibits": "E1"}],
            "exhibits": [exhibit("E1", "x")],
        });
        assert!(
            StepRegistry::standing_refusals(&fields, &shape, |_| true)
                .iter()
                .any(|e| e.field == "questions[0].exhibits"),
        );
    }

    /// An anchor is an identifier: a field whose elements are keyed by
    /// `anchor` refuses a repeated one — two exhibits called E1 make
    /// every binding to E1 ambiguous, and two questions called Q1 make
    /// `covers` vacuous for the second.
    #[test]
    fn a_repeated_anchor_is_refused() {
        let fields = exhibit_contract(1024);
        let md = serde_json::json!({
            "questions": [q("Q1", &[]), q("Q1", &[])],
            "exhibits": [exhibit("E1", "a"), exhibit("E2", "b"), exhibit("E1", "c")],
        });
        let errs = StepRegistry::standing_refusals(&fields, &md, |_| true);
        for field in ["questions", "exhibits"] {
            let e = errs
                .iter()
                .find(|e| e.field == field)
                .unwrap_or_else(|| panic!("{field} is refused: {errs:?}"));
            assert!(e.message.contains("repeated"), "{}", e.message);
        }
    }

    /// The inline bound is on the STRING, in UTF-8 bytes — the number an
    /// author reads off the file — and the refusal names the element, the
    /// key, the size and the bound.
    #[test]
    fn a_value_over_the_inline_bound_is_refused_with_both_numbers() {
        let fields = exhibit_contract(8);
        let at = serde_json::json!({ "exhibits": [exhibit("E1", "12345678")] });
        assert!(StepRegistry::standing_refusals(&fields, &at, |_| true).is_empty());
        // Nine bytes: one over. `é` is two bytes, so this is 9 bytes in
        // 8 characters — a character count would wrongly pass it.
        let over = serde_json::json!({ "exhibits": [exhibit("E1", "1234567é")] });
        let errs = StepRegistry::standing_refusals(&fields, &over, |_| true);
        let e = errs
            .iter()
            .find(|e| e.field == "exhibits[0].html")
            .unwrap_or_else(|| panic!("the value is named: {errs:?}"));
        assert!(
            e.message.contains('9') && e.message.contains('8'),
            "{}",
            e.message
        );
    }

    /// Standing refusals are judged only for the fields a write TOUCHES,
    /// plus any field that binds one it touches — so a reviewer saving
    /// `resolutions` is never refused over an exhibit someone else wrote.
    #[test]
    fn standing_refusals_judge_only_what_the_write_touches() {
        let fields = exhibit_contract(1024);
        let md = serde_json::json!({
            "questions": [q("Q1", &["E9"])],
            "exhibits": [exhibit("E1", "x"), exhibit("E1", "y")],
            "resolutions": [],
        });
        assert!(
            StepRegistry::standing_refusals(&fields, &md, |k| k == "resolutions").is_empty(),
            "a write of resolutions alone judges neither questions nor exhibits"
        );
        // Touching exhibits judges exhibits AND the questions that bind them.
        let errs = StepRegistry::standing_refusals(&fields, &md, |k| k == "exhibits");
        assert!(errs.iter().any(|e| e.field == "exhibits"), "{errs:?}");
        assert!(
            errs.iter().any(|e| e.field == "questions[0].exhibits"),
            "{errs:?}"
        );
    }

    /// And at done they are part of the completion contract, so a packet
    /// that reached review around the merge door is still refused.
    #[test]
    fn completion_holds_the_standing_refusals_too() {
        let fields = exhibit_contract(1024);
        let md = serde_json::json!({
            "questions": [q("Q1", &["E9"])],
            "exhibits": [exhibit("E1", "x")],
        });
        let err = StepRegistry::validate_authored_fields(&fields, &md).unwrap_err();
        assert!(
            err.iter().any(|e| e.field == "questions[0].exhibits"),
            "{err:?}"
        );
    }

    /// `item_one_of` (design 26a89f11's file_refs arm): an exhibit
    /// carries its bytes inline as `html` OR as a `file_ref` into the
    /// file store. Either alone is a whole exhibit; both at once is a
    /// record that says two things about one element, refused at every
    /// write that touches the field and named by element and keys.
    #[test]
    fn an_element_carrying_two_of_its_one_of_keys_is_refused_at_every_write() {
        let fields = exhibit_contract(1024);
        let by_ref = serde_json::json!({"anchor": "E2", "title": "big", "file_ref": "f-1"});
        let ok = serde_json::json!({
            "questions": [q("Q1", &["E1", "E2"])],
            "exhibits": [exhibit("E1", "<p>x</p>"), by_ref],
        });
        assert!(StepRegistry::standing_refusals(&fields, &ok, |_| true).is_empty());
        StepRegistry::validate_authored_fields(&fields, &ok)
            .expect("an inline exhibit and a file_ref exhibit are both whole");

        let both = serde_json::json!({ "exhibits": [
            {"anchor": "E1", "title": "t", "html": "<p>x</p>", "file_ref": "f-1"},
        ]});
        let errs = StepRegistry::standing_refusals(&fields, &both, |k| k == "exhibits");
        let e = errs
            .iter()
            .find(|e| e.field == "exhibits[0]")
            .unwrap_or_else(|| panic!("the element is named: {errs:?}"));
        assert!(
            e.message.contains("html") && e.message.contains("file_ref"),
            "{}",
            e.message
        );
        // Not judged by a write that touches neither.
        assert!(StepRegistry::standing_refusals(&fields, &both, |k| k == "resolutions").is_empty());
    }

    /// Carrying NONE of the one-of keys is the shape of a missing item
    /// key — judged at done, where the work must be whole, and not at
    /// every write, where a half-built element is a legitimate state. An
    /// empty string is not a value, exactly as for `item_keys`.
    #[test]
    fn an_element_carrying_none_of_its_one_of_keys_is_refused_at_done() {
        let fields = exhibit_contract(1024);
        for bare in [
            serde_json::json!({"anchor": "E1", "title": "t"}),
            serde_json::json!({"anchor": "E1", "title": "t", "html": "  "}),
            serde_json::json!({"anchor": "E1", "title": "t", "file_ref": null}),
        ] {
            let md = serde_json::json!({ "exhibits": [bare] });
            assert!(
                StepRegistry::standing_refusals(&fields, &md, |_| true).is_empty(),
                "not a standing refusal: {md}"
            );
            let err = StepRegistry::validate_authored_fields(&fields, &md).unwrap_err();
            let e = err
                .iter()
                .find(|e| e.field == "exhibits[0]")
                .unwrap_or_else(|| panic!("the element is named at done: {err:?}"));
            assert!(
                e.message.contains("html") && e.message.contains("file_ref"),
                "{}",
                e.message
            );
        }
    }

    /// The platform bundle's design-doc review step carries the exhibit
    /// contract design 26a89f11 decided: `questions` binds `exhibits`,
    /// an exhibit is `{anchor, title}` plus ONE of `html` (bounded inline
    /// at 256 KB) or `file_ref` (the file store, above it). Read from the
    /// file the registry seeds, so the protocol row and these rules
    /// cannot part.
    #[test]
    fn the_design_doc_review_step_declares_the_exhibit_contract() {
        let fields = crate::seed_loader::load_workflows(crate::registry::platform_bundle_path())
            .expect("the platform Workflow bundle parses")
            .into_iter()
            .find(|w| w.kind == "design-doc")
            .expect("the bundle carries design-doc")
            .steps
            .into_iter()
            .find(|s| s.title == "review")
            .expect("design-doc has a review step")
            .fields;
        let field = |n: &str| {
            fields
                .iter()
                .find(|f| f.name == n)
                .unwrap_or_else(|| panic!("the review step declares {n}"))
        };
        assert_eq!(field("questions").binds.as_deref(), Some("exhibits"));
        let exhibits = field("exhibits");
        assert_eq!(exhibits.field_type, "array");
        assert!(!exhibits.required, "most designs carry no exhibit");
        assert_eq!(exhibits.item_keys, vec!["anchor", "title"]);
        assert_eq!(exhibits.item_one_of, vec!["html", "file_ref"]);
        assert_eq!(exhibits.item_value_max_bytes, Some(256 * 1024));

        let md = serde_json::json!({
            "title": "t", "markdown": "m",
            "questions": [q("Q1", &["E1", "E2"])],
            "exhibits": [exhibit("E1", "<p>x</p>")],
            "resolutions": [{"anchor": "Q1", "decision": "yes"}],
        });
        let err = StepRegistry::validate_authored_fields(&fields, &md).unwrap_err();
        assert!(
            err.iter()
                .any(|e| e.field == "questions[0].exhibits" && e.message.contains("E2")),
            "{err:?}"
        );
    }

    /// Backlog fcae2bfa: a single-token type that is not a builtin
    /// (`duplicate`, emergency-merge's `green`) fell through to
    /// "unknown type spec — accept", so ANY value completed the step —
    /// a misspelt one, a number, an object. An unknown type now refuses
    /// every value and says why, because a check that cannot be run is
    /// not a pass.
    #[test]
    fn an_unknown_field_type_refuses_every_value() {
        use boss_core::job::StepField;
        let fields = vec![StepField {
            required: true,
            ..StepField::new("receipt_verdict", "green")
        }];
        for value in [
            serde_json::json!("gren"),
            serde_json::json!("green"),
            serde_json::json!(42),
            serde_json::json!({}),
        ] {
            let err = StepRegistry::validate_authored_fields(
                &fields,
                &serde_json::json!({ "receipt_verdict": value }),
            )
            .unwrap_err();
            assert!(
                err.iter().any(|e| e.field == "receipt_verdict"
                    && e.message.contains("'green' is not a field type")),
                "{err:?}"
            );
        }
    }

    /// The enum grammar is `a|b|…` with no empty member: `a||b` or a
    /// trailing pipe declares an empty-string choice nobody meant.
    #[test]
    fn a_field_type_is_a_builtin_or_an_enum_of_non_empty_values() {
        for ok in ["string", "date-time", "uri", "pass|fail", "a|b|c"] {
            assert_eq!(field_type_problem(ok), None, "{ok}");
        }
        for bad in ["green", "strng", "", "pass|", "|fail", "a||b"] {
            let why = field_type_problem(bad).unwrap_or_else(|| panic!("{bad:?} is refused"));
            assert!(why.contains("string, number"), "names the builtins: {why}");
        }
    }

    #[test]
    fn non_empty_string_is_a_known_scalar_type() {
        assert_eq!(field_type_problem("non-empty-string"), None);
    }

    #[test]
    fn non_empty_string_is_an_opt_in_scalar_with_preserved_bytes() {
        use boss_core::job::StepField;
        let field = StepField {
            required: true,
            ..StepField::new("proposal", "non-empty-string")
        };
        assert!(
            StepRegistry::validate_authored_fields(
                std::slice::from_ref(&field),
                &serde_json::json!({})
            )
            .is_err()
        );
        for value in [
            serde_json::json!(null),
            serde_json::json!(42),
            serde_json::json!(""),
            serde_json::json!(" \t\r\n"),
            serde_json::json!("\u{2003}\u{a0}"),
        ] {
            let errors = StepRegistry::validate_authored_fields(
                std::slice::from_ref(&field),
                &serde_json::json!({"proposal":value}),
            )
            .unwrap_err();
            assert!(errors.iter().any(|e| e.field == "proposal"));
        }
        for value in ["public proposal", " \tpublic\r\nproposal\u{2003}"] {
            let metadata = serde_json::json!({"proposal":value});
            assert!(
                StepRegistry::validate_authored_fields(std::slice::from_ref(&field), &metadata)
                    .is_ok()
            );
            assert_eq!(
                metadata["proposal"], value,
                "validation must not normalize signed bytes"
            );
        }
        let mut registry = StepRegistry::v1();
        registry
            .types
            .get_mut("task")
            .unwrap()
            .fields
            .push(FieldSpec {
                name: "proposal",
                field_type: "non-empty-string",
                required: true,
                description: "Test scalar contract",
                refuses: None,
            });
        assert!(
            registry
                .validate_metadata("task", &serde_json::json!({"proposal":"valid"}))
                .is_ok()
        );
        assert!(
            registry
                .validate_metadata("task", &serde_json::json!({"proposal":"\u{2003}"}))
                .is_err()
        );
    }

    #[test]
    fn original_string_scalar_still_accepts_blank_and_preserves_bytes() {
        use boss_core::job::StepField;
        let field = StepField::new("proposal", "string");
        for value in ["", " \t\r\n", "\u{2003}\u{a0}", " unchanged \n"] {
            let metadata = serde_json::json!({"proposal":value});
            assert!(
                StepRegistry::validate_authored_fields(std::slice::from_ref(&field), &metadata)
                    .is_ok()
            );
            assert_eq!(metadata["proposal"], value);
        }
    }

    /// The step-type bundle is the other place a field type is declared
    /// (`seeds/step_types.toml`); it is held to the same grammar here so
    /// a bundle row cannot declare a type the validator cannot run.
    #[test]
    fn every_bundled_step_type_field_declares_a_known_type() {
        let bad: Vec<String> = all_v1_types()
            .iter()
            .flat_map(|t| {
                t.fields.iter().filter_map(move |f| {
                    field_type_problem(f.field_type)
                        .map(|why| format!("{}.{}: {why}", t.kind, f.name))
                })
            })
            .collect();
        assert!(bad.is_empty(), "{bad:#?}");
    }

    #[test]
    fn authored_fields_validate_in_union_with_the_bundle() {
        use boss_core::job::StepField;
        let fields = vec![
            StepField {
                required: true,
                ..StepField::new("counter_offer_cents", "integer")
            },
            StepField::new("notes", "string"),
        ];
        // Missing required authored field → error naming it.
        let err =
            StepRegistry::validate_authored_fields(&fields, &serde_json::json!({ "notes": "x" }))
                .unwrap_err();
        assert!(err.iter().any(|e| e.field == "counter_offer_cents"));
        // Wrong type → error; right shape → ok.
        assert!(
            StepRegistry::validate_authored_fields(
                &fields,
                &serde_json::json!({ "counter_offer_cents": "not-an-int" }),
            )
            .is_err()
        );
        assert!(
            StepRegistry::validate_authored_fields(
                &fields,
                &serde_json::json!({ "counter_offer_cents": 125_00 }),
            )
            .is_ok()
        );
        // No authored fields → permissive.
        assert!(StepRegistry::validate_authored_fields(&[], &serde_json::json!("x")).is_ok());
    }

    #[test]
    fn completion_defaults_human_and_gates_are_agent() {
        let reg = StepRegistry::v1();
        // Unmarked kinds default to Human — labor + judgment stay on the
        // human workforce (brewing, sign-off).
        assert_eq!(
            reg.get("production-consume").unwrap().completion,
            Completion::Human
        );
        assert_eq!(reg.get("sign-off").unwrap().completion, Completion::Human);
        // demand-gate is agent-executed — the dispatcher resolves it at
        // computer speed on step.ready, not the human workforce.
        assert_eq!(
            reg.get("demand-gate").unwrap().completion,
            Completion::Agent
        );
    }
}
