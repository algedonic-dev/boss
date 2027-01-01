//! Job Kind Registry — see docs/architecture-decisions.md §Jobs,
//! Workflows, Steps.
//!
//! Every Job is an instance of a Workflow. This module defines the
//! registry shape (`WorkflowSpec`), the port every adapter implements
//! (`WorkflowRegistry`), and the in-memory + postgres adapters.
//!
//! The registry is append-only: every edit to a kind creates a new
//! `(kind, version+1)` row. Only one row per `kind` has
//! `status = Active` at a time, enforced by a partial unique index
//! on the Postgres side and by an invariant in the in-memory adapter.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use crate::step_registry::{Completion, StepRegistry};
use async_trait::async_trait;
use boss_core::actor::ActorId;
use boss_core::job::{Assurance, Job, JobId, Step, StepId, StepStatus, Subject};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// The ordinary completion rule, shared by adapters and HTTP settling.
/// Keep it in the domain rather than making another domain reader depend
/// on the in-memory storage adapter. The old public adapter path re-exports it.
pub fn compute_job_status(steps: &[Step]) -> boss_core::job::JobStatus {
    use boss_core::job::JobStatus;
    let all_terminal = steps
        .iter()
        .all(|s| matches!(s.status, StepStatus::Completed | StepStatus::Skipped));
    // An outstanding sign-off keeps the packet open. Completion validation
    // normally prevents this; the status reader remains defensive.
    let signed = steps.iter().all(|s| s.sign_offs_satisfied());
    if !steps.is_empty() && all_terminal && signed {
        JobStatus::Closed
    } else {
        JobStatus::Open
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorkflowStatus {
    Draft,
    Active,
    Retired,
    /// A draft that met traffic and lost (backlog 50ded63d): an
    /// experiment admitted packets to it, so it cannot be discarded —
    /// they run its text — and it must never go live. Kept as history,
    /// served by `get_version` like any row, and invisible to `publish`,
    /// which promotes only a `Draft`. Workflow rows only: the other
    /// registries sharing this enum keep a three-word CHECK.
    Rejected,
}

impl WorkflowStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Active => "active",
            Self::Retired => "retired",
            Self::Rejected => "rejected",
        }
    }

    /// Did this row ever pass the publish gate? Active and retired
    /// rows did; a draft never has, and a rejected row is a draft that
    /// never will (backlog 50ded63d). Every reader asking "was this
    /// version published" asks here, so a rejected row answers exactly
    /// as the draft it was — the live write path and a later replay
    /// read the same answer for a row that changed status in between.
    pub fn was_published(&self) -> bool {
        matches!(self, Self::Active | Self::Retired)
    }
}

impl std::str::FromStr for WorkflowStatus {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "draft" => Ok(Self::Draft),
            "active" => Ok(Self::Active),
            "retired" => Ok(Self::Retired),
            "rejected" => Ok(Self::Rejected),
            other => Err(format!("unknown job kind status: {other}")),
        }
    }
}

/// One step in a Workflow: a typed unit of work plus the predicate
/// that decides when it becomes eligible to run.
///
/// `title` is a stable kebab-case slug, unique within the Workflow.
/// Predicates reference it as `steps.<title>.done` /
/// `steps.<title>.metadata.<field>`; the implicit step DAG is
/// recovered from which titles each `ready_when` mentions. The
/// human-facing label comes from `title_template` (or a humanized
/// `title` when that's blank).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StepSpec {
    /// Stable slug + predicate identifier, unique within the
    /// Workflow. Kebab-case (`mash-in`, `cfo-approval`).
    pub title: String,
    /// StepType slug from the StepType registry.
    pub kind: String,
    /// Predicate over the workflow's state — `true` when this step
    /// is eligible to advance from `pending` to `ready`. Evaluated
    /// by the shared `boss-expr` DSL against `(subject, job
    /// metadata, prior step states)`. `"true"` marks a trigger
    /// step that fires at Job open. Vocabulary:
    /// docs/architecture-decisions.md §Jobs, Workflows, Steps.
    pub ready_when: String,
    /// Marks this step as an outcome. Reaching `Completed` on a
    /// terminal step closes the Job and stamps the outcome label.
    /// Multiple terminals per Workflow is normal (success /
    /// rejection / abandonment paths all terminate).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal: Option<Terminal>,
    /// Human display label; `{subject.<field>}` + `{day…}` tokens
    /// expand at materialization. Blank → humanized `title`.
    #[serde(default)]
    pub title_template: String,
    /// Role codes that must each stamp the materialized step in its
    /// current shape before completion (the sign-off contract). The marker
    /// `"@authority_role"` resolves to this step's `authority_role`
    /// at materialization.
    #[serde(default)]
    pub sign_offs_required: Vec<String>,
    /// The weakest stamp this step accepts. Protocol data: raising a
    /// step to `presence` is a Workflow edit, not a deploy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assurance_required: Option<boss_core::job::Assurance>,
    /// How long this step's work actually takes, in hours. Executors
    /// pacing a step (the sim workforce's duration-gated completion)
    /// prefer this over the StepType kind's `typical_duration_hours` —
    /// a `task`-kind fermentation ferments for the 168h its Workflow
    /// says, not the kind's one-workday default. `None` means "the
    /// kind's typical duration", so every existing spec is unchanged.
    /// Protocol data, not a code path (§9): correcting a duration is a
    /// Workflow edit, not a deploy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_hours: Option<f64>,
    /// Optional protocol-authored resource demand. Missing means zero demand;
    /// pool capacity remains a separate registry fact (console design D1/D2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<crate::resources::ResourceBill>,
    /// The split of `duration_hours` into its two real meanings
    /// (d64fe2d2, David's Q2: "we can split those two times").
    ///
    /// `labor_hours` is what a PERSON spends — the input to per-person
    /// capacity, where the Q3 norm caps one person at 8 labor-hours a
    /// day. `wall_clock_hours` is what the CALENDAR spends —
    /// fermentation holds 168h of wall clock and ~0 of labor; an ACH
    /// window is days of calendar and minutes of attention.
    ///
    /// Executors pace by the wall-clock leg (`wall_clock_hours`, then
    /// `duration_hours`, then the kind's typical) and meter capacity
    /// by `labor_hours` ONLY where it is authored — an unauthored spec
    /// meters nothing, so every existing Workflow is unchanged (the
    /// Q3 rider: realism is a configuration expectation reviewed at
    /// protocol-authoring time, not a sweep invariant). Protocol data,
    /// not a code path (§9): correcting either is a Workflow edit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labor_hours: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wall_clock_hours: Option<f64>,
    /// Step-authored completion-contract fields (inline
    /// authoring) — validated in union with the kind bundle's fields,
    /// so vocabulary that isn't shared needs no registry row.
    #[serde(default)]
    pub fields: Vec<boss_core::job::StepField>,
    #[serde(default)]
    pub authority_role: Option<String>,
    /// Leave this step UNASSIGNED for whoever holds `authority_role`
    /// to claim, instead of the dispatcher handing it to one person.
    ///
    /// The dispatcher's role-assignment loop resolves a role-gated
    /// step to a single eligible employee and assigns it. Where a role
    /// has one holder that is not routing, it is a permanent
    /// nomination: every `platform-admin` step in the system is
    /// assigned to the same person, and nobody else — human or agent —
    /// can pick one up even when they hold the role. Measured
    /// 2026-08-18: all six open design reviews assigned to `emp-david`,
    /// none claimable, which is why answered reviews still read as his
    /// queue.
    ///
    /// CLAIMABILITY IS NOT AUTHORITY, which is what makes this safe.
    /// `authority_role` still decides who MAY claim and complete; this
    /// only decides whether the packet arrives pre-nominated or waits
    /// in a role queue. Nothing here widens what an actor is permitted
    /// to do, and policy is still enforced at the claim.
    ///
    /// Protocol data, not a code path (§9): making a step claimable is
    /// a Workflow edit, not a deploy. `None` means today's behaviour,
    /// so every existing spec is unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimable: Option<bool>,
    /// Credential principal permitted to execute this step (design f623e425).
    /// This does not grant policy authority or activate a live declaration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<String>,
    /// WHO THIS STEP IS FOR, declared once (design f5ebd2e1, backlog
    /// 67a58840). A closed set of shapes — an individual, a role, a
    /// department, a named station — from which today's three placement
    /// keys are DERIVED by [`crate::audience::selectors_for`] and written
    /// onto the packet at materialisation. `authority_role` above is the
    /// legacy spelling of the `role` shape and is kept as the projection
    /// so every existing reader (the assignment query, the projected
    /// `q.<role>.<kind>` stations, the workflow editor) keeps working
    /// unchanged; the seed loader fills it in from a `role` audience,
    /// and the publish lint refuses a step that declares both and
    /// disagrees. `None` means today's behaviour, exactly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience: Option<crate::audience::Audience>,
    /// HOW AN AGENT RUNS THIS STEP, declared once (design c87fb59b car
    /// 1, backlog 028891cf): `agent = { profile = "builder", model =
    /// "opus-5[1m]", budget_usd = 5, effort = "high" }`. The prompt is
    /// the step's own `procedure`. Projected at materialisation by
    /// [`crate::agent_spec::projection`] onto four plain step-metadata
    /// keys (`agent_profile`, `agent_model`, `agent_budget_usd`,
    /// `agent_effort`) the way an audience projects, so a station's
    /// `step.metadata_equals` and the claim door read the packet. The
    /// publish lint refuses a model the rate card cannot price and a
    /// budget that is not positive. `None` means today's behaviour,
    /// exactly: nothing is written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<crate::agent_spec::AgentSpec>,
    /// WHO IS MEANT TO MOVE THIS STEP, declared (backlog 9ca41c08, design
    /// 393bdef6): a machine, an agent or a person. What the IT map's
    /// automation reading holds each step's recorded `completed_by`
    /// against, so a step declared `machine` that people keep moving
    /// reads as a defect, and one declared for hands that nobody moves
    /// by hand reads as a candidate to harden. `None` means the class is
    /// read off the row ([`StepSpec::executor_class`]). Protocol data,
    /// editable live like `claimable`: declaring it is a Workflow edit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor_class: Option<ExecutorClass>,
    /// Record predicates carried by steps admitted under this version.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub eligibility: Vec<crate::eligibility::Predicate>,
    #[serde(default)]
    pub metadata_defaults: serde_json::Value,
}

/// The three classes of CPU a step can be moved by, matching the
/// classes [`boss_core::actor::ActorId`] records: an automation, an
/// agent, a person.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExecutorClass {
    Machine,
    Agent,
    Human,
}

impl StepSpec {
    /// The step's executor class: the declared one, or else the one
    /// the facts on the row already carry — an `agent` block is an
    /// agent; `metadata_defaults.human_only` is a person; a StepType
    /// the dispatcher completes itself is a machine (`Completion::Agent`
    /// means the DISPATCHER executes it, not an LLM — the naming trap in
    /// `step_registry.rs` — and `External` / `AutoOnMaterialize` are
    /// completed by an event or at materialisation). Otherwise a person,
    /// which is `Completion`'s own default.
    pub fn executor_class(&self, types: &crate::step_registry::StepRegistry) -> ExecutorClass {
        use crate::step_registry::Completion;
        if let Some(declared) = self.executor_class {
            return declared;
        }
        if self.agent.is_some() {
            return ExecutorClass::Agent;
        }
        if crate::human_only::declared(&self.metadata_defaults) {
            return ExecutorClass::Human;
        }
        match types.get(&self.kind).map(|t| t.completion) {
            Some(Completion::Agent | Completion::External | Completion::AutoOnMaterialize) => {
                ExecutorClass::Machine
            }
            _ => ExecutorClass::Human,
        }
    }

    /// The placement keys this step projects — the ONE reader's door
    /// for "who is this for" on a spec. An audience wins outright; a
    /// step that declares none projects its legacy `authority_role`
    /// alone, which is today's behaviour unchanged.
    pub fn selectors(&self) -> crate::audience::Selectors {
        match &self.audience {
            Some(audience) => crate::audience::selectors_for(audience),
            None => crate::audience::Selectors {
                authority_role: self.authority_role.clone(),
                ..Default::default()
            },
        }
    }
}

/// An outcome marker on a terminal step. Reaching `Completed` on a
/// step that carries one closes the Job with this outcome label.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Terminal {
    /// User-facing outcome: "succeeded" | "rejected" | "abandoned"
    /// | "cancelled" + domain-specific ("paid", "shipped",
    /// "skipped", "resold").
    pub outcome: String,
}

/// A cross-Job trigger declaration. When a Job of the parent
/// Workflow transitions to `closed`, the runtime spawns one new Job
/// per entry in `on_complete_create`.
///
/// A rule like "completing a wholesale-order Job creates an invoice
/// Job" lives as a row on the parent Workflow, the same way the step
/// graph does — not as a branch in core code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobTrigger {
    /// Workflow slug to spawn. Must resolve to an active Workflow
    /// row when the trigger fires; an unresolvable kind logs a
    /// warning and the trigger is skipped (not fatal).
    pub kind: String,
    /// Where the new Job's subject comes from:
    ///
    /// - `"same"` (default) — reuse the closing Job's subject
    ///   verbatim. Common for chained workflows that share an
    ///   anchor (a sale Job and its invoice both reference the
    ///   same customer).
    /// - `"metadata:<key>"` — read the closing Job's
    ///   `metadata.<key>` as a string id; the new Job's
    ///   subject_kind comes from the spawned Workflow's first
    ///   `subject_kinds` entry.
    #[serde(default = "default_subject_source")]
    pub subject_source: String,
    /// Static metadata to seed onto the new Job. Values may use
    /// `{closing.metadata.<key>}` placeholders; the runtime expands
    /// them at trigger time. Empty object = no seed.
    #[serde(default)]
    pub metadata_seed: serde_json::Value,
}

fn default_subject_source() -> String {
    "same".to_string()
}

/// A full registry row. All fields serialize directly to the
/// `workflows` JSONB columns with the same names.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowSpec {
    pub kind: String,
    pub version: i32,
    pub status: WorkflowStatus,
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
    pub category: String,
    pub subject_kinds: Vec<String>,
    /// The flat set of steps. The DAG is implicit in the steps'
    /// `ready_when` predicates — no separate tier / edge structure.
    pub steps: Vec<StepSpec>,
    #[serde(default)]
    pub metadata_schema: serde_json::Value,
    #[serde(default)]
    pub entitlements: serde_json::Value,
    /// Workflow-level display/routing hints — distinct from the
    /// per-Job metadata and from `metadata_schema` (which describes
    /// per-Job fields). The first key is `surfaces`: which
    /// operational pages a Workflow appears on. Same
    /// `serde_json::Value` round-trip shape as `metadata_schema` /
    /// `entitlements`; serializes to the `metadata` JSONB column.
    #[serde(default)]
    pub metadata: serde_json::Value,
    /// Workflows to spawn when a Job of this kind closes. The
    /// runtime that fires triggers reads this list off the row;
    /// data shape is shipped here, the runtime hook lands in a
    /// follow-up. Empty list = no triggers (the common case).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub on_complete_create: Vec<JobTrigger>,
    pub owning_team: String,
    #[serde(default)]
    pub authoring_job_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
}

impl WorkflowSpec {
    /// Build a system-owned active v1 row for seeding.
    pub fn platform_seed(
        kind: impl Into<String>,
        label: impl Into<String>,
        category: impl Into<String>,
        subject_kinds: Vec<String>,
        steps: Vec<StepSpec>,
    ) -> Self {
        Self {
            kind: kind.into(),
            version: 1,
            status: WorkflowStatus::Active,
            label: label.into(),
            description: None,
            category: category.into(),
            subject_kinds,
            steps,
            metadata_schema: serde_json::json!({}),
            entitlements: serde_json::json!({}),
            metadata: serde_json::json!({}),
            on_complete_create: Vec::new(),
            owning_team: "platform".to_string(),
            authoring_job_id: None,
            created_at: Utc::now(),
        }
    }

    /// The outcome a live step at `sort_order` closes its Job with, if
    /// it is a declared terminal. A live Step pairs back to its StepSpec
    /// by index (== `sort_order`, the materializer's contract).
    pub fn terminal_outcome_at(&self, sort_order: i32) -> Option<&str> {
        let i = usize::try_from(sort_order).ok()?;
        self.steps
            .get(i)?
            .terminal
            .as_ref()
            .map(|t| t.outcome.as_str())
    }

    /// The outcome a Job whose steps have these `(sort_order,
    /// completed)` pairs has CLOSED with: the completed declared
    /// terminal lowest in sort order, in whatever order the pairs
    /// arrive. This is the ONE statement of that rule (5f99cd11): the
    /// catch-all close that can race the terminal close (228c9a7d), the
    /// metadata merge's check of an outcome repair, and `boss job
    /// outcome` all derive it here, so they cannot name two. The rule
    /// owns the ordering because its callers read steps from different
    /// places — the store, and a job GET's JSON — and a copy that
    /// sorted beside one that did not was how two of them could
    /// disagree about the same packet.
    pub fn completed_terminal_outcome(
        &self,
        steps: impl IntoIterator<Item = (i32, bool)>,
    ) -> Option<&str> {
        steps
            .into_iter()
            .filter(|&(_, completed)| completed)
            .filter_map(|(sort_order, _)| {
                self.terminal_outcome_at(sort_order)
                    .map(|outcome| (sort_order, outcome))
            })
            .min_by_key(|&(sort_order, _)| sort_order)
            .map(|(_, outcome)| outcome)
    }
}

// ---------------------------------------------------------------------------
// Platform kinds. Every one is a file under infra/platform/workflows/,
// published by `boss-platform-workflow-seed`; the builders that follow
// are #[cfg(test)] residue, kept only as the bundle-fidelity test's
// expected value. `platform_workflows()` — the code-resident roster the
// bootstrap reconciler reads at every boss-jobs-api start — has been
// empty since 2026-09-11. See docs/architecture-decisions.md
// §Jobs, Workflows, Steps (Workflows bootstrap through Jobs).
// ---------------------------------------------------------------------------

/// Build the canonical `regenerate-deployment` WorkflowSpec.
///
/// A regen drops the database and rebuilds it: schema, seed, six
/// months of backfilled history, then live. It is the highest-stakes
/// routine operation the platform has — it destroys data on purpose,
/// takes hours, and every step of it lived in one person's head and a
/// shell script until now.
///
/// The Subject is the DEPLOYMENT (`custom`, id `/deployment/<name>`),
/// so "what regens has this box had, and why" is a Subject-history
/// question rather than something reconstructed from journald.
///
/// Every required field here is a thing that actually went wrong on
/// 2026-08-07, which is the only defensible reason to make a person
/// fill something in:
///
/// - `artifacts` exists because five separate stale-binary incidents
///   happened that day — a library built instead of a binary, a
///   binary that survived two build attempts, one copied over itself,
///   seventeen seed binaries that would have written the old schema
///   into the new database, and one whose mtime was NEWER than the
///   source change it was missing. Verifying artifacts is the step
///   everyone skips because the build said "Finished".
/// - `reset.destroying` is required because "clean start" should be a
///   decision recorded with the numbers, not a shrug. Say what is
///   being destroyed before destroying it.
/// - `backfill.went_live` is required because the transition is the
///   load-bearing claim of the whole design, and the temptation is to
///   assert it from a clean compile. It is confirmed by warp reaching
///   1.0 on a running clock or it is not confirmed.
/// - `verify.checks` is required because a sweep can pass vacuously —
///   the ledger replay-check went green that day on data that no
///   longer contained the case it had been failing on.
///
/// Step graph:
///  -1. `requested` — someone asked for a regen
///   0. `scope`     — why, and what it destroys (human-gated)
///   1. `build`     — release artifacts
///   2. `artifacts` — prove the built thing is the deployed thing
///   3. `deploy`    — install, including the non-service binaries
///   4. `reset`     — the destructive step (human-gated)
///   5. `backfill`  — synthetic past, then the go-live transition
///   6. `verify`    — schema, registry, invariants
///   999. `complete` / `abandoned`
// Kept only as the fidelity test's expected value — see
// `the_platform_bundle_matches_the_specs_it_replaced`. Out of
// `platform_workflows()`, so the lib build has no caller.
#[cfg(test)]
fn regenerate_deployment_spec() -> WorkflowSpec {
    /// A step in the chain, gated on its predecessor, carrying one
    /// required record of what was done.
    fn linked(title: &str, after: &str, label: &str, field: &str, human: bool) -> StepSpec {
        StepSpec {
            title: title.into(),
            kind: "task".into(),
            ready_when: format!("steps.{after}.done"),
            title_template: label.into(),
            authority_role: if human {
                Some("platform-admin".into())
            } else {
                None
            },
            fields: vec![boss_core::job::StepField {
                required: true,
                ..boss_core::job::StepField::new(field, "string")
            }],
            ..Default::default()
        }
    }

    let steps = vec![
        StepSpec {
            title: "requested".into(),
            kind: "trigger".into(),
            ready_when: "true".into(),
            title_template: "Regen requested".into(),
            metadata_defaults: serde_json::json!({
                "trigger_kind": "operator",
                "trigger_name": "operator-requests-a-regen",
            }),
            ..Default::default()
        },
        // Human-gated: a regen is destructive and nobody should be
        // able to start one without saying why.
        StepSpec {
            title: "scope".into(),
            kind: "task".into(),
            ready_when: "steps.requested.done".into(),
            title_template: "Why, and what it destroys".into(),
            authority_role: Some("platform-admin".into()),
            fields: vec![
                boss_core::job::StepField {
                    required: true,
                    ..boss_core::job::StepField::new("reason", "string")
                },
                boss_core::job::StepField {
                    required: true,
                    ..boss_core::job::StepField::new("destroying", "string")
                },
            ],
            ..Default::default()
        },
        linked(
            "build",
            "scope",
            "Build release artifacts",
            "source_ref",
            false,
        ),
        linked(
            "artifacts",
            "build",
            "Prove the built thing is the deployed thing",
            "verified",
            false,
        ),
        linked("deploy", "artifacts", "Install", "deployed", false),
        // The destructive one. Gated on a person even though every
        // step around it can be automated: the whole Workflow exists
        // so this moment is a recorded decision.
        linked("reset", "deploy", "Drop and reseed", "baseline", true),
        linked(
            "backfill",
            "reset",
            "Backfill, then go live",
            "went_live",
            false,
        ),
        linked(
            "verify",
            "backfill",
            "Verify the new world",
            "checks",
            false,
        ),
        StepSpec {
            title: "complete".into(),
            kind: "outcome".into(),
            ready_when: "steps.verify.done".into(),
            title_template: "Regen complete".into(),
            metadata_defaults: serde_json::json!({ "outcome_kind": "completed" }),
            terminal: Some(Terminal {
                outcome: "regenerated".into(),
            }),
            ..Default::default()
        },
        // A regen that fails partway is the normal bad case and leaves
        // a deployment in a known-broken state, so it needs an
        // outcome. Same gate as ship-a-change, for the same reason:
        // an ungated terminal that is ready gets completed by the
        // dispatcher, which would close a regen as abandoned the
        // moment its scope was declared.
        StepSpec {
            title: "abandoned".into(),
            kind: "outcome".into(),
            // BOTH halves are load-bearing. `steps.scope.done` is the
            // DAG edge — the viability lint rejects a step no trigger
            // can reach, and gating on metadata alone left this one
            // orphaned. The marker is what stops it being ready by
            // default, which is what let the dispatcher close a Job
            // the moment its scope was declared.
            ready_when: "steps.scope.done AND job.metadata.abandoned = \"true\"".into(),
            title_template: "Abandoned".into(),
            metadata_defaults: serde_json::json!({ "outcome_kind": "aborted" }),
            terminal: Some(Terminal {
                outcome: "abandoned".into(),
            }),
            ..Default::default()
        },
    ];

    let mut spec = WorkflowSpec::platform_seed(
        "regenerate-deployment",
        "Regenerate a deployment",
        "platform",
        vec!["custom".into()],
        steps,
    );
    spec.metadata = serde_json::json!({ "department": "it", "owner_role": "platform-admin" });
    spec.description = Some(
        "Drop a deployment's database and rebuild it: schema, seed, backfilled history, \
         then live. The Subject is the deployment, so \"what regens has this box had, and \
         why\" answers from Subject history. Two steps are gated on a person — declaring \
         why it is happening, and the destructive reset itself — and the rest record what \
         was done at each stage. Note the bootstrap gap: a deployment cannot run the \
         Workflow that regenerates it, so the Job lives wherever the operator is."
            .to_string(),
    );
    spec
}

/// Every Workflow that ships baked into the platform binary. Read by
/// `boss-jobs-api`'s startup reconciler — `kind_registry
/// .bootstrap_reconcile(&platform_workflows())` runs on every boot,
/// inserting missing rows / refreshing drifted bootstrap-owned
/// rows / preserving operator-edited rows.
///
/// EMPTY since 2026-09-11, and required to stay that way. A new platform
/// protocol is a file under infra/platform/workflows/ — never an entry
/// here, never a TOML-loader exception, never a direct
/// `INSERT INTO workflows`. `seedable_platform_workflows()` below is
/// what answers "every kind a deployment has".
/// The path to the platform Workflow bundle, resolved from this crate.
///
/// A DIRECTORY, one `<kind>.toml` per protocol, read in file-name order
/// by `seed_loader::load_workflows`. It was one file until 2026-09-08,
/// when two protocol cars parked in one day and the second was left
/// behind on the tail conflict — the same shape CLAUDE.md §9a records
/// for `manifest.txt`, collapsed the same way: adding a kind is
/// dropping a file in, touching no shared line.
pub fn platform_bundle_path() -> &'static str {
    concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../infra/platform/workflows"
    )
}

/// EVERY kind a deployment has: the Rust roster PLUS the bundle.
///
/// `platform_workflows()` alone stopped being that answer the moment
/// kinds began moving to infra/platform/workflows/, and the gap is
/// silent in exactly the wrong way — a test that seeds only the roster
/// still compiles, still runs, and gets `unknown or inactive job kind`
/// at the first create, so the assertion it was written for never
/// executes. Four suites failed that way the day `ship-a-change`
/// converted; each had been passing while testing nothing.
///
/// Anything standing up a registry that is meant to resemble a
/// deployment wants this, not the roster.
pub fn seedable_platform_workflows() -> Vec<WorkflowSpec> {
    if std::env::var("BOSS_DEMO_EMPTY_ROSTER").is_ok() {
        return Vec::new();
    }
    let mut all = platform_workflows();
    all.extend(
        crate::seed_loader::load_workflows(platform_bundle_path())
            .expect("the platform Workflow bundle parses"),
    );
    all
}

pub fn platform_workflows() -> Vec<WorkflowSpec> {
    // EMPTY, AND THAT IS THE DESTINATION, not a gap.
    //
    // Every platform protocol is a file under infra/platform/workflows/,
    // published by `boss-platform-workflow-seed`. The last four left
    // this list on 2026-09-11: `design-doc-review` and the three
    // `maintenance_spec` chores (backup / audit-integrity /
    // ledger-replay).
    //
    // A kind here was a protocol that could not be changed without
    // building and shipping a binary — CLAUDE.md's three-layers reading
    // calls that a protocol leaked into the substrate — and one
    // `bootstrap_reconcile` re-asserts on every boot, so an operator's
    // edit to the live row was reverted at the next pod roll
    // (68331085). It also made a wrong value unable to drift back:
    // `maintenance_spec` handed its description to `platform_seed`'s
    // CATEGORY slot, and every new deployment reproduced the mistake
    // until the code was fixed (6c796f75).
    //
    // So this is kept as an empty roster rather than deleted, because
    // reconcile's insert / republish / preserve contract is still a port
    // method with a live adapter pair, and the emptiness is what is
    // load-bearing: `infra/lint/the-live-protocols-are-the-authored-
    // protocols.sh` requires this body to read exactly `vec![]`, so a
    // new platform protocol cannot arrive here as a literal without
    // deleting that check. Retiring reconcile itself is a separate
    // change with its own blast radius.
    //
    // The builders survive below under #[cfg(test)] as the fidelity
    // test's expected value — the proof the bundle says exactly what the
    // code used to. They are deleted for real once that test has
    // watched a release go by.
    vec![]
}

/// Which `user-feedback` step a triage disposition opens, and whether
/// reaching it ends the Job on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedbackBranch {
    /// The step's `spec_slug` — the stable machine-facing identifier
    /// (`investigate`, `design-review`, …), which is what a caller
    /// addressing the step across the HTTP surface matches on.
    pub slug: String,
    /// `true` for `duplicate` / `declined`: the branch IS a declared
    /// terminal, so triage closes the Job outright and there is no
    /// open step for anything downstream to complete.
    pub terminal: bool,
}

/// Which branch step the `user-feedback` triage disposition
/// `disposition` opened — the fork's routing table, answered from the
/// shipped spec rather than from a second list.
///
/// Every branch's eligibility is `steps.triage.done AND
/// steps.triage.metadata.disposition = "<value>"`, so the mapping
/// disposition → step already exists in the Workflow; this reads it
/// back out instead of restating it. A branch renamed in
/// `user_feedback_spec` moves this answer with it, which is the point
/// (CLAUDE.md §9a — the fact stays in one place instead of drifting
/// against a hardcoded table).
///
/// `None` for a disposition no branch claims — an unknown value, or
/// one the viability lint has yet to catch.
pub fn feedback_branch_for_disposition(disposition: &str) -> Option<FeedbackBranch> {
    let needle = format!("steps.triage.metadata.disposition = \"{disposition}\"");
    // READS THE BUNDLE, because that is where the protocol lives now.
    // The §9a point is unchanged — this still derives the mapping from
    // the protocol rather than restating it — but the source moved from
    // a Rust function to `infra/platform/workflows/` (e332a320).
    // Parsed once: the bundle is a build-time artefact of the tree, not
    // something that changes under a running process.
    static SPEC: std::sync::OnceLock<Option<WorkflowSpec>> = std::sync::OnceLock::new();
    let spec = SPEC.get_or_init(|| {
        crate::seed_loader::load_workflows(platform_bundle_path())
            .ok()?
            .into_iter()
            .find(|w| w.kind == "user-feedback")
    });
    spec.as_ref()?
        .steps
        .iter()
        .find(|s| s.ready_when.contains(&needle))
        .map(|s| FeedbackBranch {
            slug: s.title.clone(),
            terminal: s.terminal.is_some(),
        })
}

/// Build the canonical `design-doc-review` WorkflowSpec.
///
/// The "system models its own development" workflow: a design doc
/// under `docs/design/` becomes the Subject of one of these Jobs; the
/// review-design step (custom Step UX plugin) gates completion on
/// every open question being addressed.
///
/// Step graph:
/// -1. `trigger`        — author opened design doc for review
///  0. `review-design`  — plugin-rendered: lists open questions,
///                        captures a resolution per question,
///                        blocks completion until all questions
///                        have a resolution recorded. Resolutions
///                        live on the step, which IS the record;
///                        settled material folds into the ADR each
///                        release.
///  999. `outcome`      — review complete; decisions captured
///
/// TEST-ONLY since 2026-09-11: the protocol is authored at
/// infra/platform/workflows/design-doc-review.toml, and this survives as
/// `the_platform_bundle_matches_the_specs_it_replaced`'s expected value.
/// Deleted once that test has watched a release go by.
#[cfg(test)]
fn design_doc_review_spec() -> WorkflowSpec {
    let steps = vec![
        StepSpec {
            title: "open".into(),
            kind: "trigger".into(),
            ready_when: "true".into(),
            title_template: "Design doc opened for review".into(),
            metadata_defaults: serde_json::json!({
                "trigger_kind": "operator",
                "trigger_name": "design-doc-author-opens-review",
            }),
            ..Default::default()
        },
        StepSpec {
            title: "review".into(),
            kind: "review-design".into(),
            ready_when: "steps.open.done".into(),
            title_template: "Review design doc — address open questions".into(),
            authority_role: Some("platform-admin".into()),
            // doc_path is stamped AT MATERIALIZATION from the Job's
            // subject (the doc path IS the subject id) — atomically,
            // in the same write that creates the step. It must never
            // rely on a follow-up PUT: a second write loses
            // read-overlay-write races against dispatcher assignment
            // and workforce completion, and terminal-metadata
            // immutability then seals the empty value (the
            // 2026-07-14 "doc_path is empty" incident).
            metadata_defaults: serde_json::json!({
                "doc_path": "{subject.id}",
                "resolutions": [],
            }),
            ..Default::default()
        },
        StepSpec {
            title: "reviewed".into(),
            kind: "outcome".into(),
            ready_when: "steps.review.done".into(),
            title_template: "Design reviewed — decisions captured".into(),
            metadata_defaults: serde_json::json!({ "outcome_kind": "completed" }),
            terminal: Some(Terminal {
                outcome: "completed".into(),
            }),
            ..Default::default()
        },
    ];

    let mut spec = WorkflowSpec::platform_seed(
        "design-doc-review",
        "Review a design doc",
        "platform",
        vec!["custom".into()],
        steps,
    );
    // Q7: same platform-admin ownership as workflow-design — the
    // review step's authority is platform-admin already, but the
    // explicit owner_role keeps both meta-kinds resolvable even if
    // step shapes change.
    spec.metadata = serde_json::json!({ "department": "it", "owner_role": "platform-admin" });
    spec.description = Some(
        "Meta-kind: every design doc under docs/design/ gets reviewed via a Job of this kind. \
         The `review-design` step uses a custom Step UX plugin that reads the questions the \
         packet carries and gates completion until each one has a recorded resolution. \
         Resolutions land on the step, which IS the record; each release, settled material \
         folds into `docs/architecture-decisions.md`. A LEGACY packet carrying only a \
         `doc_path` and no questions is no longer readable: the corpus index that parsed \
         `### Qn:` headings out of the file was deleted on 2026-09-10 (backlog f5da586c), \
         and the surface says so rather than fetching a service that is gone. \
         Replaces the in-app decision-tracker surface retired on 2026-05-03."
            .to_string(),
    );
    spec
}

// ---------------------------------------------------------------------------
// Materialization — turn a spec + subject into concrete Steps
// ---------------------------------------------------------------------------

/// Flatten a Subject into `{subject.<field>}` lookup pairs for title
/// template expansion. A Subject is uniformly `(kind, id)`, so this
/// exposes `{subject.id}` and `{subject.kind}` for every kind.
fn subject_fields(subject: &Subject) -> Vec<(&'static str, &str)> {
    // Subject is uniformly (kind, id). Templates use
    // `{subject.id}` and `{subject.kind}`.
    vec![("id", subject.id.as_str()), ("kind", subject.kind.as_str())]
}

/// Substitute the step-title token alphabet: `{subject.<field>}` and
/// `{metadata.<field>}`, the same two namespaces `expand_metadata`
/// exposes to `metadata_defaults`. A title is the sentence telling a
/// human what this step is asking of them, so it gets the same per-Job
/// context the step's metadata already had.
///
/// Scalar metadata only (string/number/bool), matching
/// `expand_metadata`: an object or array has no sensible rendering in
/// a title, and stringifying one would produce a worse label than
/// leaving the token alone.
///
/// An unknown token is left LITERAL rather than blanked, which is the
/// same choice `{day…}` makes without a date anchor: a visible
/// `{metadata.typo}` in the UI is a bug report, whereas silently
/// emitting "Inspect: " reads as finished work.
fn expand_title(template: &str, subject: &Subject, job_metadata: &serde_json::Value) -> String {
    let mut out = template.to_string();
    for (field, value) in subject_fields(subject) {
        out = out.replace(&format!("{{subject.{field}}}"), value);
    }
    if let Some(map) = job_metadata.as_object() {
        for (key, value) in map {
            let rendered = match value {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Number(n) => n.to_string(),
                serde_json::Value::Bool(b) => b.to_string(),
                _ => continue,
            };
            out = out.replace(&format!("{{metadata.{key}}}"), &rendered);
        }
    }
    out
}

/// Recursive `{subject.<field>}` + `{day...}` substitution over
/// a JSON metadata-defaults blob. Walks every string leaf in the
/// value (object keys + array elements + nested objects). Keys
/// are not substituted — the placeholder lives in values.
///
/// Supported tokens:
///   - `{subject.<field>}` — per-Job subject context (every call)
///   - `{day}` — the Job's open day, when `date_anchor` is `Some`
///   - `{day_minus_<N>}` — open day minus N calendar days
///   - `{day_plus_<N>}` — open day plus N calendar days
///
/// Date substitution is opt-in via `date_anchor`. When `None`,
/// `{day...}` tokens stay as literal placeholders — that keeps
/// the live-API path (which has no sim day) honest about
/// "this template requires a date anchor" instead of silently
/// stamping `Utc::now()`. The brewery's biweekly-payroll Workflow
/// uses this for `period_start = "{day_minus_13}"` so each
/// run's period derives from the sim day instead of a hardcoded
/// 2026-01-* literal (which left the labor-absorption credit
/// to 6100 Payroll un-offset by the payroll DR within the same
/// FY and broke period close).
fn expand_metadata(
    template: &serde_json::Value,
    subject: &Subject,
    job_metadata: &serde_json::Value,
    date_anchor: Option<chrono::NaiveDate>,
) -> serde_json::Value {
    use serde_json::Value;
    let fields = subject_fields(subject);
    // Scalar Job-metadata fields, exposed as `{metadata.<field>}` so a spawned
    // Job can parameterize its steps' metadata_defaults — e.g. the reorder rule
    // passes the triggering `part_sku` into the restock's PO line so each
    // restock buys one ingredient instead of a fixed full-catalog bundle.
    let meta_fields: Vec<(String, String)> = job_metadata
        .as_object()
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| match v {
                    Value::String(s) => Some((k.clone(), s.clone())),
                    Value::Number(n) => Some((k.clone(), n.to_string())),
                    Value::Bool(b) => Some((k.clone(), b.to_string())),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    fn substitute_day(out: &mut String, day: chrono::NaiveDate) {
        // Cheap-and-clean exact replace for {day}, then offset
        // tokens via a small regex-free scan. The token alphabet
        // is `{day_minus_<digits>}` / `{day_plus_<digits>}` —
        // anything else is left alone.
        *out = out.replace("{day}", &day.format("%Y-%m-%d").to_string());
        for prefix in ["{day_minus_", "{day_plus_"] {
            while let Some(start) = out.find(prefix) {
                let after = start + prefix.len();
                let Some(end_rel) = out[after..].find('}') else {
                    break;
                };
                let end = after + end_rel;
                let digits = &out[after..end];
                let Ok(n) = digits.parse::<i64>() else {
                    // Malformed token — replace with itself to avoid an
                    // infinite loop, then bail.
                    let token = &out[start..=end].to_string();
                    *out = out.replacen(token, &format!("__{token}__"), 1);
                    break;
                };
                let offset = if prefix.starts_with("{day_minus_") {
                    -n
                } else {
                    n
                };
                let stamped = (day + chrono::Duration::days(offset))
                    .format("%Y-%m-%d")
                    .to_string();
                let token = &out[start..=end].to_string();
                *out = out.replacen(token, &stamped, 1);
            }
        }
    }
    /// A default written as EXACTLY `{metadata.<key>}` whose Job value
    /// is an array or an object is substituted whole, not stringified.
    ///
    /// Without this, structured Job metadata cannot reach a step at
    /// all: `meta_fields` above keeps only String/Number/Bool, so an
    /// array is not in the substitution table, the token matches
    /// nothing, and the step is materialized carrying the literal text
    /// `{metadata.questions}`. Silent, and it looks like the spawn rule
    /// failed to bind.
    ///
    /// That is why a design review opens blank (defect 6f40b23f). The
    /// review plugin renders `step.metadata.questions` when the packet
    /// carries its own work, and falls back to fetching the doc from a
    /// service the cluster does not route. The questions could not ride
    /// into the step even when the spawn bound them onto the Job.
    ///
    /// SCALARS ARE DELIBERATELY UNTOUCHED. They already substitute
    /// correctly, and whole-value substitution would change their TYPE
    /// — `{metadata.count}` returns String("5") today and would start
    /// returning Number(5), which `check_metadata_defaults_values`
    /// type-checks against the StepType's declared field. Narrowing
    /// this to the case that is currently broken keeps every existing
    /// template byte-identical.
    fn whole_value<'a>(s: &str, job_meta: &'a serde_json::Value) -> Option<&'a serde_json::Value> {
        let key = s.strip_prefix("{metadata.")?.strip_suffix('}')?;
        // One token and nothing else — `"{metadata.a}{metadata.b}"` is
        // string concatenation and has no whole-value reading.
        if key.contains('{') || key.contains('}') {
            return None;
        }
        match job_meta.get(key) {
            Some(v @ (Value::Array(_) | Value::Object(_))) => Some(v),
            _ => None,
        }
    }

    fn walk(
        v: &serde_json::Value,
        fields: &[(&'static str, &str)],
        meta_fields: &[(String, String)],
        job_meta: &serde_json::Value,
        date_anchor: Option<chrono::NaiveDate>,
    ) -> serde_json::Value {
        match v {
            Value::String(s) => {
                if let Some(whole) = whole_value(s, job_meta) {
                    return whole.clone();
                }
                let mut out = s.clone();
                for (field, value) in fields {
                    let token = format!("{{subject.{field}}}");
                    out = out.replace(&token, value);
                }
                for (field, value) in meta_fields {
                    let token = format!("{{metadata.{field}}}");
                    out = out.replace(&token, value);
                }
                if let Some(day) = date_anchor {
                    substitute_day(&mut out, day);
                }
                Value::String(out)
            }
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|x| walk(x, fields, meta_fields, job_meta, date_anchor))
                    .collect(),
            ),
            Value::Object(map) => {
                let mut out = serde_json::Map::with_capacity(map.len());
                for (k, v) in map {
                    out.insert(
                        k.clone(),
                        walk(v, fields, meta_fields, job_meta, date_anchor),
                    );
                }
                Value::Object(out)
            }
            other => other.clone(),
        }
    }
    walk(template, &fields, &meta_fields, job_metadata, date_anchor)
}

/// Turn a `WorkflowSpec` + concrete `Subject` + fresh `JobId` into
/// ready-to-insert `Step` rows. Step IDs come from the
/// caller-provided closure so deterministic callers (sim) can use a
/// monotonic counter while runtime paths use `StepId::new()`.
///
/// Eager materialization (Workflow v2): **every** step is created at
/// Job open. Each step's `blocked_by` is the set of upstream steps
/// its `ready_when` predicate references; its initial status is
/// decided by [`reevaluate`] against the open-time state (no step
/// done yet) — trigger / subject-gated predicates flip straight to
/// `Ready`, the rest stay `Pending`. `sort_order` is the step's
/// index in `spec.steps`, which [`reevaluate`] relies on to pair a
/// live `Step` back to its `StepSpec`.
///
/// `{day}` tokens in `metadata_defaults` stay literal — call
/// [`materialize_steps_at`] when the open day is known so the
/// payroll / period-end family of fields gets sim-derived dates.
pub fn materialize_steps<F>(
    spec: &WorkflowSpec,
    subject: &Subject,
    job_id: JobId,
    job_metadata: &serde_json::Value,
    step_id_fn: F,
) -> Vec<Step>
where
    F: FnMut() -> StepId,
{
    materialize_steps_at(spec, subject, job_id, job_metadata, step_id_fn, None, None)
}

/// Same as [`materialize_steps`] but expands `{day}`,
/// `{day_minus_<N>}`, `{day_plus_<N>}` tokens in step
/// `metadata_defaults` against `date_anchor`. The sim engine passes
/// `Some(day)` so each Job's metadata reflects the sim's clock; live
/// API paths pass `Some(state.clock.now().await.now.date_naive())`.
pub fn materialize_steps_at<F>(
    spec: &WorkflowSpec,
    subject: &Subject,
    job_id: JobId,
    job_metadata: &serde_json::Value,
    mut step_id_fn: F,
    date_anchor: Option<chrono::NaiveDate>,
    step_registry: Option<&StepRegistry>,
) -> Vec<Step>
where
    F: FnMut() -> StepId,
{
    // Allocate one StepId per spec step, in order, and remember each
    // step's slug → id so a predicate's `steps.<slug>` references
    // resolve to concrete StepIds for the denormalized `blocked_by`
    // edge list the SPA renders the DAG from.
    let ids: Vec<StepId> = spec.steps.iter().map(|_| step_id_fn()).collect();
    let slug_to_id: std::collections::HashMap<&str, StepId> = spec
        .steps
        .iter()
        .zip(&ids)
        .map(|(s, id)| (s.title.as_str(), *id))
        .collect();

    let mut steps: Vec<Step> = Vec::with_capacity(spec.steps.len());
    for (idx, (spec_step, id)) in spec.steps.iter().zip(&ids).enumerate() {
        let title = if spec_step.title_template.is_empty() {
            humanize_slug(&spec_step.title)
        } else {
            expand_title(&spec_step.title_template, subject, job_metadata)
        };
        let merged = merge_metadata(&spec_step.metadata_defaults, spec_step);
        // Per-Job context flows through `{subject.<field>}` + `{day…}`
        // substitution so side-effect-bound steps emit per-Job-distinct
        // facts instead of identical deterministic defaults.
        let metadata = expand_metadata(&merged, subject, job_metadata, date_anchor);
        let blocked_by: Vec<StepId> = predicate_step_refs(&spec_step.ready_when)
            .iter()
            .filter_map(|slug| slug_to_id.get(slug.as_str()).copied())
            .collect();
        steps.push(Step {
            id: *id,
            job_id,
            kind: spec_step.kind.clone(),
            title,
            spec_slug: Some(spec_step.title.clone()),
            // The protocol's requirement travels onto the packet at
            // materialisation, like every other step property — so an
            // in-flight step keeps the assurance its Workflow version
            // declared even if the protocol is later edited.
            assurance_required: spec_step.assurance_required,
            // An `individual` audience is born assigned — the one key
            // the assignment query's individual arm reads. Every other
            // shape (and no audience) is born unassigned, as before. A
            // bound one is born assigned to whoever the packet's field
            // names (backlog 65396fb4); admission refuses one naming no
            // one before anything is written.
            assignee_id: match &spec_step.audience {
                Some(audience) => crate::audience::selectors_on(audience, job_metadata).assignee_id,
                None => spec_step.selectors().assignee_id,
            },
            status: StepStatus::Pending,
            sort_order: idx as i32,
            blocked_by,
            sign_offs_required: spec_step
                .sign_offs_required
                .iter()
                .filter_map(|r| {
                    if r == "@authority_role" {
                        spec_step.selectors().authority_role
                    } else {
                        Some(r.clone())
                    }
                })
                .collect(),
            sign_offs: Vec::new(),
            fields: spec_step.fields.clone(),
            completed_on: None,
            completed_by: None,
            completed_at: None,
            metadata,
            notes: None,
            // Materialisation stays pure: the admission handler stamps
            // the active plugin version before it builds STEP_CREATED,
            // so the event and the row carry one value (aba364fe).
            step_plugin_version: 0,
            embedded_job: None,
        });
    }

    // Trigger provenance: a trigger describes a job-creation condition
    // and has no work of its own, so it is terminal the instant the Job
    // exists — the firing trigger is `Completed`, its alternatives
    // `Skipped` (the branch not taken). Resolved BEFORE the readiness
    // pass so a downstream `steps.<trigger>.done` predicate sees the
    // fired trigger as `.done` and promotes in the same call. Skipped
    // when no registry is supplied: the pure helper path then leaves
    // the trigger `Ready` for a marker handler to complete, while the
    // create path resolves it here.
    if let Some(registry) = step_registry {
        resolve_triggers(registry, &mut steps, job_metadata, date_anchor);
    }
    // Open-time readiness pass: flip the subject-gated steps to Ready
    // (or provably-N/A steps to Skipped).
    reevaluate(spec, &mut steps, subject, job_metadata);
    steps
}

/// The admission half of the completion contract: every `(step, field)`
/// a filer still owes on a freshly materialized step graph.
///
/// A field declared `filled_by = "filer"` (registry data on the
/// Workflow row) is one the work is not doable without — a design
/// review's `markdown`, the thing under review. Required-at-done would
/// detonate its absence on the EXECUTOR mid-work, the party least able
/// to fix it; this check moves the refusal to admission, where the
/// filer is still on the line. Completion validation is unchanged —
/// the field stays required-at-done too, this just catches it first.
///
/// "Missing" is: no key, an explicit `null`, or a whole-string
/// unexpanded `{metadata.<key>}` token. The third is the binding
/// idiom's honest failure — a spec binds a filer field with
/// `metadata_defaults = { markdown = "{metadata.markdown}" }`, and
/// [`expand_metadata`] deliberately leaves an unmatched token literal
/// as a visible bug report. Admission is where that report becomes a
/// refusal instead of riding to the reviewer as prose. Prose that
/// merely contains a token is a value; only an exact single-token
/// string reads as unexpanded.
///
/// Steps are named by `spec_slug` (the stable machine-facing id the
/// filer authored against), falling back to `title` for steps born
/// outside a spec.
///
/// A field that declares `item_keys` is checked for SHAPE as well as
/// presence: the value must be an array, and every element an object
/// carrying each named key as a non-empty string. A miss is reported
/// as `field[i].key` so the 422 names the element, not just the field.
/// Presence and shape are the same refusal: a `questions` array whose
/// elements have no `title` renders as "nothing to review", which is
/// exactly what an absent `questions` renders as.
pub fn missing_filer_fields(steps: &[Step]) -> Vec<(String, String)> {
    steps
        .iter()
        .flat_map(|step| {
            step.fields
                .iter()
                .filter(|f| f.required && f.filled_by == boss_core::job::FilledBy::Filer)
                .flat_map(|f| filer_field_misses(f, step.metadata.get(&f.name)))
                .map(|field| {
                    (
                        step.spec_slug.clone().unwrap_or_else(|| step.title.clone()),
                        field,
                    )
                })
        })
        .collect()
}

/// Every miss on one filer field: the bare name when the value is
/// absent, else one `name[i].key` per element key the shape lacks.
fn filer_field_misses(
    field: &boss_core::job::StepField,
    value: Option<&serde_json::Value>,
) -> Vec<String> {
    if filer_value_missing(value) {
        return vec![field.name.clone()];
    }
    // The two types a row opts in to whose name IS the shape: a blank
    // `non-empty-string` is no reason given, and an array where one
    // `object` is owed is several things where the protocol takes one
    // (design 71f1113a D2, one privilege change per packet). Completion
    // would refuse both, on the person signing; the filer can fix them.
    if matches!(field.field_type.as_str(), "non-empty-string" | "object")
        && let Some(value) = value
        && crate::step_registry::validate_field_type(&field.name, &field.field_type, value).is_err()
    {
        return vec![format!("{} (not of type {})", field.name, field.field_type)];
    }
    if field.item_keys.is_empty() && field.item_one_of.is_empty() {
        return Vec::new();
    }
    let Some(items) = value.and_then(|v| v.as_array()) else {
        return vec![format!("{} (not an array)", field.name)];
    };
    let blank = |item: &serde_json::Value, key: &str| {
        item.get(key)
            .and_then(|v| v.as_str())
            .is_none_or(|s| s.trim().is_empty())
    };
    items
        .iter()
        .enumerate()
        .flat_map(|(i, item)| {
            let keys = field
                .item_keys
                .iter()
                .filter(move |key| blank(item, key))
                .map(move |key| format!("{}[{i}].{key}", field.name));
            // An element carrying none of its one-of keys (design
            // 26a89f11) is missing its one required choice, named as the
            // alternatives it could have carried.
            let choice = (!field.item_one_of.is_empty()
                && field.item_one_of.iter().all(|k| blank(item, k)))
            .then(|| format!("{}[{i}].({})", field.name, field.item_one_of.join("|")));
            keys.chain(choice)
        })
        .collect()
}

fn filer_value_missing(value: Option<&serde_json::Value>) -> bool {
    match value {
        None | Some(serde_json::Value::Null) => true,
        Some(v) => is_unexpanded_metadata_token(v),
    }
}

/// True iff the value is a string that is EXACTLY one `{metadata.<key>}`
/// token — the literal a `metadata_defaults` binding leaves behind when
/// the Job's metadata had nothing to bind. Mirrors `whole_value`'s key
/// extraction: one token, nothing else, no nested braces.
fn is_unexpanded_metadata_token(v: &serde_json::Value) -> bool {
    v.as_str().is_some_and(|s| {
        s.strip_prefix("{metadata.")
            .and_then(|rest| rest.strip_suffix('}'))
            .is_some_and(|key| !key.is_empty() && !key.contains(['{', '}']))
    })
}

/// Resolve `auto-on-materialize` (trigger) steps to their terminal
/// status at Job open: the firing trigger becomes `Completed`, every
/// alternative becomes `Skipped`. A trigger names a job-creation
/// condition and carries no completion logic of its own, so it is
/// terminal the instant the Job exists — never transient Ready work an
/// executor or the dispatcher's marker handler picks up. This is the
/// honest form of "every trigger fires regardless of spawn cause": only
/// the trigger that actually fired is recorded as `Completed`.
///
/// Which trigger fired is read from the Job's `metadata.trigger_name`
/// (stamped by the `jobs.spawn` rule that opened the Job, or absent for
/// operator-opened Jobs): the trigger step whose own
/// `metadata.trigger_name` matches it fires. With no provenance — an
/// operator-opened Job, a sole trigger, or a name that matches none —
/// the first trigger fires (the compat fallback). Downstream predicates
/// that fan in from multiple triggers use `steps.a.done OR steps.b.done`
/// and `.done` is `Completed`-only, so a `Skipped` alternative correctly
/// does not satisfy them.
///
/// Trigger steps are identified by the `AutoOnMaterialize` completion
/// property, never the kind name (no-step-kind-match). Returns the
/// indices whose status changed, for the caller's `step.created`
/// emission.
fn resolve_triggers(
    registry: &StepRegistry,
    steps: &mut [Step],
    job_metadata: &serde_json::Value,
    date_anchor: Option<chrono::NaiveDate>,
) -> Vec<usize> {
    let trigger_idxs: Vec<usize> = steps
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            registry
                .get(&s.kind)
                .is_some_and(|st| st.completion == Completion::AutoOnMaterialize)
        })
        .map(|(i, _)| i)
        .collect();
    if trigger_idxs.is_empty() {
        return Vec::new();
    }

    let job_trigger = job_metadata.get("trigger_name").and_then(|v| v.as_str());
    let firing = job_trigger
        .and_then(|name| {
            trigger_idxs.iter().copied().find(|&i| {
                steps[i]
                    .metadata
                    .get("trigger_name")
                    .and_then(|v| v.as_str())
                    == Some(name)
            })
        })
        .or_else(|| trigger_idxs.first().copied());

    let mut changed = Vec::new();
    for &i in &trigger_idxs {
        let next = if Some(i) == firing {
            StepStatus::Completed
        } else {
            StepStatus::Skipped
        };
        if steps[i].status != next {
            steps[i].status = next;
            if next == StepStatus::Completed {
                steps[i].completed_on = date_anchor;
            }
            changed.push(i);
        }
    }
    changed
}

/// Stamp completion provenance on steps newly completed by admission.
///
/// [`resolve_triggers`] completes the firing trigger with the day it has
/// (`completed_on`), because materialization is pure and holds no clock
/// finer than the date anchor. The admission handler supplies the
/// instant and the identified signer, when present. A filing cannot
/// supply evidence a step separately requires for completion.
pub fn stamp_born_completions(
    steps: Vec<Step>,
    at: DateTime<Utc>,
    admitted_by: Option<&ActorId>,
    registry: &StepRegistry,
) -> Vec<Step> {
    steps
        .into_iter()
        .map(|s| {
            if s.status == StepStatus::Completed && s.completed_at.is_none() {
                let from_admission = admitted_by.filter(|_| {
                    registry.get(&s.kind).is_some_and(|kind| {
                        kind.completion == Completion::AutoOnMaterialize
                            && kind.assurance_floor == Assurance::Session
                            && kind.sign_offs_required.is_empty()
                    }) && s.assurance_required.unwrap_or_default() == Assurance::Session
                        && s.sign_offs_required.is_empty()
                        && !crate::human_only::declared(&s.metadata)
                });
                Step {
                    completed_at: Some(at),
                    completed_by: s.completed_by.or_else(|| from_admission.cloned()),
                    ..s
                }
            } else {
                s
            }
        })
        .collect()
}

/// Humanize a kebab-case slug into a display title: `mash-in` →
/// `Mash in`. Used when a `StepSpec` declares no `title_template`.
fn humanize_slug(slug: &str) -> String {
    let mut s = slug.replace('-', " ");
    if let Some(first) = s.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    s
}

/// The upstream step slugs a predicate reads — its `steps.<slug>.…`
/// paths — sorted + deduped. Powers the denormalized `blocked_by`
/// edge list and the satisfiability check in [`reevaluate`]. An
/// unparseable predicate contributes no refs; the viability lint is
/// what rejects those at author / publish / boot time.
pub fn predicate_step_refs(ready_when: &str) -> Vec<String> {
    let Ok(expr) = boss_expr::parse(ready_when) else {
        return Vec::new();
    };
    let mut slugs: Vec<String> = boss_expr::references(&expr)
        .into_iter()
        .filter(|path| path.len() >= 2 && path[0] == "steps")
        .map(|path| path[1].clone())
        .collect();
    slugs.sort();
    slugs.dedup();
    slugs
}

/// Does this predicate reference mutable Job state (`job.metadata.*`)?
/// Step terminality proves nothing about such a predicate — the
/// metadata can be written later (a marker like `merged = "true"`
/// arrives at merge time, long after every referenced step is done) —
/// so `reevaluate` must never infer Skipped from it (aa9980c8: four
/// ship-a-change Jobs closed with their Merged outcome skipped 134ms
/// after boarding).
pub fn predicate_refs_job_metadata(ready_when: &str) -> bool {
    let Ok(expr) = boss_expr::parse(ready_when) else {
        return false;
    };
    boss_expr::references(&expr)
        .into_iter()
        .any(|path| path.first().map(|s| s == "job").unwrap_or(false))
}

/// Pair each SPEC step with the JOB step that carries its slug.
/// `pairing[i]` is the index into `steps` for `spec.steps[i]`, or
/// `None` when the packet has no step for that spec step.
///
/// WHY THIS EXISTS. Predicates are not stored on the step row (there is
/// no `ready_when` column), so advancement has to re-associate spec
/// steps with job steps on every pass. That association used to be the
/// INDEX, which made the step list's shape load-bearing: one step
/// appended to a live job — and `POST /api/jobs/{id}/steps` is a public
/// route — misaligned every pair after it. The old guard called that
/// FROZEN and evaluated nothing, correctly, because the alternative was
/// worse: `build_context` keys the context by spec slug while reading
/// the positionally-paired step, so a misaligned job answers
/// `steps.triage.done` with a DIFFERENT step's status. Design review
/// 32a4e70d froze exactly this way on 2026-08-13 and surfaced only as
/// "I finished it and it is still there".
///
/// The step row has carried `spec_slug` since; this is the durable fix
/// the old guard named and deferred — pairing by name, extra steps
/// simply ignored.
///
/// IDENTITY WHEN SLUGS ARE ABSENT. A step materialized before the
/// column exists has `spec_slug: None`, and for those packets the index
/// is the only association there is. Falling back wholesale (rather than
/// per step) keeps such a packet behaving exactly as it does today
/// instead of half-pairing it, which would be a new failure mode.
///
/// SAFETY PROPERTY, AND THE FIRST TEST: when every slug is present and
/// matches the spec in order, this returns the identity — so every
/// healthy packet is paired precisely as before.
fn pair_steps(spec: &WorkflowSpec, steps: &[Step]) -> Vec<Option<usize>> {
    let all_slugged = !steps.is_empty() && steps.iter().all(|s| s.spec_slug.is_some());
    if !all_slugged {
        return (0..spec.steps.len())
            .map(|i| (i < steps.len()).then_some(i))
            .collect();
    }
    let mut by_slug: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for (j, s) in steps.iter().enumerate() {
        if let Some(slug) = s.spec_slug.as_deref() {
            // First occurrence wins, so a duplicated slug is resolved
            // deterministically rather than by iteration order.
            by_slug.entry(slug).or_insert(j);
        }
    }
    spec.steps
        .iter()
        .map(|ss| by_slug.get(ss.title.as_str()).copied())
        .collect()
}

/// Build the predicate-evaluation payload for a Job's current state:
/// `{ subject, job: { metadata }, steps: { <slug>: { done, metadata } } }`.
/// `job` is what the caller says the packet carries: a station frame's
/// steps read more of it than the packet's own ([`frame_view`]).
/// `steps` is keyed by each `StepSpec.title` slug and read through
/// `pairing`, so the value under a slug is that slug's step — see
/// [`pair_steps`] for why reading it positionally was a defect.
///
/// A spec step the packet does not have is OMITTED rather than faked.
/// `eval_ready_when` already treats a missing reference as unknown,
/// which is the honest answer; inserting `done: false` would assert
/// that a step nobody materialized is incomplete.
fn build_context(
    spec: &WorkflowSpec,
    steps: &[Step],
    pairing: &[Option<usize>],
    subject: &Subject,
    job: &serde_json::Value,
) -> serde_json::Value {
    let mut steps_obj = serde_json::Map::new();
    for (i, spec_step) in spec.steps.iter().enumerate() {
        let Some(step) = pairing.get(i).copied().flatten().and_then(|j| steps.get(j)) else {
            continue;
        };
        steps_obj.insert(
            spec_step.title.clone(),
            serde_json::json!({
                "done": step.status == StepStatus::Completed,
                "metadata": step.metadata,
            }),
        );
    }
    serde_json::json!({
        "subject": serde_json::to_value(subject).unwrap_or(serde_json::Value::Null),
        "job": job,
        "steps": serde_json::Value::Object(steps_obj),
    })
}

/// Evaluate a `ready_when` predicate against a context payload.
/// `None` on a parse error, an eval error (e.g. a referenced metadata
/// field the upstream step hasn't set yet), or a non-boolean result.
/// Workflow predicates are pure boolean / field / comparison
/// expressions, so no helper functions are registered.
fn eval_ready_when(ready_when: &str, payload: &serde_json::Value) -> Option<bool> {
    let expr = boss_expr::parse(ready_when).ok()?;
    let ctx = boss_expr::Context {
        payload,
        helpers: &boss_expr::NoHelpers,
    };
    boss_expr::eval(&expr, &ctx).ok()?.as_bool()
}

/// True iff every step that step `idx`'s predicate references has
/// reached a terminal state (`Completed` / `Skipped`) — i.e. no
/// future change can flip its `ready_when`. Unknown refs (which the
/// lint forbids) count as terminal so a stray reference can't wedge a
/// step `Pending` forever.
fn refs_all_terminal(
    spec: &WorkflowSpec,
    steps: &[Step],
    pairing: &[Option<usize>],
    idx: usize,
) -> bool {
    let Some(spec_step) = spec.steps.get(idx) else {
        return true;
    };
    predicate_step_refs(&spec_step.ready_when)
        .iter()
        .all(|slug| {
            // Resolve the slug to its SPEC position, then through the
            // pairing to the job step. Going straight from spec index to
            // `steps[index]` was the same positional assumption
            // `build_context` made — see [`pair_steps`].
            spec.steps
                .iter()
                .position(|s| &s.title == slug)
                .and_then(|i| pairing.get(i).copied().flatten())
                .and_then(|j| steps.get(j))
                .map(|s| matches!(s.status, StepStatus::Completed | StepStatus::Skipped))
                .unwrap_or(true)
        })
}

/// Re-evaluate every `Pending` step against the current Job state,
/// promoting `Pending → Ready` when its `ready_when` is satisfied, or
/// `Pending → Skipped` when it is provably unsatisfiable (every step
/// it references is terminal and the predicate still won't hold).
/// Returns the indices whose status changed so the caller can emit
/// the matching `step.updated` events.
///
/// The single readiness engine shared by the live API (boss-jobs
/// http) and the simulator (which builds audit_log directly). Steps
/// must be in spec order (`sort_order == index`); the materializer
/// guarantees that. Iterates to a fixpoint so a `Skipped` cascade —
/// one skip making a downstream predicate's refs all-terminal —
/// settles in a single call. A spec/steps length mismatch (only
/// possible if a Workflow was republished mid-flight with a different
/// step count) is treated as "leave everything as-is."
/// Has this job's step list diverged from the spec it was admitted
/// under? Exposed so a caller with the job id in hand can report WHICH
/// job, which [`reevaluate`] cannot.
///
/// THIS NO LONGER MEANS FROZEN. It used to: pairing was positional, so
/// any length mismatch stopped advancement permanently. Since steps
/// pair by slug ([`pair_steps`]) a diverged job keeps moving, and this
/// reports a shape worth looking at rather than a death certificate.
///
/// Divergence is now "a spec step has no row on this job" — the case
/// that genuinely cannot advance — OR a plain count mismatch, which
/// catches extra rows the spec does not describe. A packet with extra
/// steps still advances; it is simply carrying something unexplained.
pub fn steps_diverged_from_spec(spec: &WorkflowSpec, steps: &[Step]) -> bool {
    let pairing = pair_steps(spec, steps);
    pairing.iter().any(Option::is_none) || spec.steps.len() != steps.len()
}

pub fn reevaluate(
    spec: &WorkflowSpec,
    steps: &mut [Step],
    subject: &Subject,
    job_metadata: &serde_json::Value,
) -> Vec<usize> {
    let pairing = pair_steps(spec, steps);

    // A DIVERGED SHAPE IS NO LONGER FATAL — it is reported.
    //
    // This used to bail outright, freezing the job forever, because
    // pairing was positional and one appended step misaligned every
    // pair after it. `POST /api/jobs/{id}/steps` is a public route, so
    // any protocol that added a step to a live job froze it that way,
    // and it did: design review 32a4e70d, 2026-08-14, sat with its
    // review completed and its terminal pending, and the only symptom
    // was "I finished it and it is still there".
    //
    // Pairing by slug removes the misalignment, so extra job steps are
    // simply ignored and the job keeps moving. It stays LOUD because a
    // shape that does not match its protocol is still worth knowing
    // about: a spec step with no job step can never advance, and this
    // is the only place that can see it.
    let unpaired: Vec<&str> = spec
        .steps
        .iter()
        .zip(&pairing)
        .filter(|(_, p)| p.is_none())
        .map(|(s, _)| s.title.as_str())
        .collect();
    if !unpaired.is_empty() || steps.len() != spec.steps.len() {
        tracing::warn!(
            spec_steps = spec.steps.len(),
            job_steps = steps.len(),
            unpaired = ?unpaired,
            "job steps diverged from its workflow spec — pairing by slug and \
             continuing; steps listed as unpaired have no row on this job and \
             cannot advance"
        );
    }

    advance(spec, steps, &pairing, subject, &packet_view(job_metadata))
}

/// What a packet's own steps read of it: its metadata.
fn packet_view(job_metadata: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "metadata": job_metadata })
}

/// WHAT A STATION FRAME'S STEPS READ OF THEIR PACKET (backlog 4d416279):
/// its metadata, and two facts the record already holds, so no step has
/// to be completed by anyone to repeat them.
///
/// - `job.returned.station` and `job.returned.outcome`: the last station
///   to return into this frame, or the return that was routed here
///   ([`crate::station_frames::StationFrame::last_return`]). A parent's
///   terminal needs it. A marker is completed as soon as it is ready, so
///   one that waited only on the parent's own steps would return the
///   parent while its child stood open; a station's route completes a
///   terminal only when its `ready_when` holds.
/// - `job.unheld`: no open step of the packet carries a `hold` or an
///   operator's stop, as a held car's `review` does, and a car owes no
///   release ([`crate::car_release::owes_a_release`]). A released hold is
///   written `false` and reads as none ([`crate::stranded::marked`]), but
///   so is one cleared with no release, and a frame that moved on that
///   cannot be moved back when the dock holds the car again (9d7a6b57).
///
/// An absent fact is false, so each is named for the side that lets a
/// packet go: read where it is not given, it holds. It is not given to
/// the packet's OWN protocol, nor to a frame's steps while its admission
/// makes them, before the frame's first readiness pass.
fn frame_view(
    job: &Job,
    frame: &crate::station_frames::StationFrame,
    steps: &[Step],
) -> serde_json::Value {
    let braked = steps.iter().any(|step| {
        !matches!(step.status, StepStatus::Completed | StepStatus::Skipped)
            && (crate::stranded::marked(&step.metadata, "hold").is_some()
                || crate::car::has_operator_stop(&step.metadata))
    });
    let owes_a_release = job.kind == crate::regions::CAR_KIND
        && crate::car_release::owes_a_release(&crate::regions::packet_value(job, steps));
    let unheld = !braked && !owes_a_release;
    serde_json::json!({
        "metadata": job.metadata,
        "returned": frame.last_return,
        "unheld": unheld,
    })
}

#[derive(Debug, thiserror::Error)]
pub enum FrameReadinessError {
    #[error("station frame is pinned to another packet")]
    PacketMismatch,
    #[error("station frame has already returned")]
    ReturnedFrame,
    #[error("station frame is pinned to {kind}@v{version}")]
    WorkflowMismatch { kind: String, version: i32 },
    #[error("station frame must admit exactly the steps of its pinned workflow")]
    StepCount,
    #[error("station frame step {0} is missing, duplicated, or does not match its pinned spec")]
    StepIdentity(StepId),
}

/// Run the readiness fixpoint for the current frame from audit replay (ac03ddee).
/// The caller supplies the exact pinned workflow, even if it has since retired.
/// Only admitted step IDs participate. The returned indices refer to the input
/// packet rows, and all identity checks happen before any status changes.
pub fn reevaluate_station_frame(
    job: &Job,
    frame: &crate::station_frames::StationFrame,
    spec: &WorkflowSpec,
    steps: &mut [Step],
) -> Result<Vec<usize>, FrameReadinessError> {
    let pairing = pair_frame(job, frame, spec, steps)?;
    let view = frame_view(job, frame, steps);
    Ok(advance(spec, steps, &pairing, &job.subject, &view))
}

/// [`read_step`] for a step a station frame admitted (backlog 71bfc9f7),
/// as [`reevaluate_station_frame`] would judge it: the frame's own pairing
/// and what a frame's steps read of their packet ([`frame_view`]).
pub fn read_frame_step(
    job: &Job,
    frame: &crate::station_frames::StationFrame,
    spec: &WorkflowSpec,
    steps: &[Step],
    step_id: &StepId,
) -> Result<ProtocolReading, FrameReadinessError> {
    let pairing = pair_frame(job, frame, spec, steps)?;
    let view = frame_view(job, frame, steps);
    let ctx = build_context(spec, steps, &pairing, &job.subject, &view);
    Ok(read_paired(spec, steps, &pairing, &ctx, step_id))
}

/// Whether `when` holds over what the steps of `frame` read
/// ([`frame_view`]). A frame that cannot be judged by `spec`, and a
/// predicate that answers no yes or no, hold nothing.
pub(crate) fn frame_holds(
    job: &Job,
    frame: &crate::station_frames::StationFrame,
    spec: &WorkflowSpec,
    steps: &[Step],
    when: &str,
) -> bool {
    let Ok(pairing) = pair_frame(job, frame, spec, steps) else {
        return false;
    };
    let view = frame_view(job, frame, steps);
    let ctx = build_context(spec, steps, &pairing, &job.subject, &view);
    eval_ready_when(when, &ctx) == Some(true)
}

/// Pair each step of `spec` with the row `frame` admitted for it, by step
/// id, or say why this frame cannot be judged by it.
fn pair_frame(
    job: &Job,
    frame: &crate::station_frames::StationFrame,
    spec: &WorkflowSpec,
    steps: &[Step],
) -> Result<Vec<Option<usize>>, FrameReadinessError> {
    let admitted = &frame.admitted;
    if admitted.job_id != job.id {
        return Err(FrameReadinessError::PacketMismatch);
    }
    if frame.returned.is_some() {
        return Err(FrameReadinessError::ReturnedFrame);
    }
    if spec.kind != admitted.workflow_kind || spec.version != admitted.workflow_version {
        return Err(FrameReadinessError::WorkflowMismatch {
            kind: admitted.workflow_kind.clone(),
            version: admitted.workflow_version,
        });
    }
    if admitted.step_ids.is_empty() || admitted.step_ids.len() != spec.steps.len() {
        return Err(FrameReadinessError::StepCount);
    }
    let mut by_id = HashMap::with_capacity(admitted.step_ids.len());
    for (index, &id) in admitted.step_ids.iter().enumerate() {
        if id.inner().as_uuid().is_nil() || by_id.insert(id, index).is_some() {
            return Err(FrameReadinessError::StepIdentity(id));
        }
    }
    let mut pairing = vec![None; spec.steps.len()];
    for (index, step) in steps.iter().enumerate() {
        let Some(&spec_index) = by_id.get(&step.id) else {
            continue;
        };
        if step.job_id != job.id
            || step.spec_slug.as_deref() != Some(spec.steps[spec_index].title.as_str())
            || pairing[spec_index].replace(index).is_some()
        {
            return Err(FrameReadinessError::StepIdentity(step.id));
        }
    }
    if let Some(index) = pairing.iter().position(Option::is_none) {
        return Err(FrameReadinessError::StepIdentity(admitted.step_ids[index]));
    }
    Ok(pairing)
}

/// The engine's own fixpoint, with no report of the shape it ran over:
/// [`reevaluate`] warns about a diverged shape once per write and then
/// calls this; [`moves_owed`] calls it every few minutes over every open
/// packet, where the same warning would be noise.
fn advance(
    spec: &WorkflowSpec,
    steps: &mut [Step],
    pairing: &[Option<usize>],
    subject: &Subject,
    job: &serde_json::Value,
) -> Vec<usize> {
    let mut changed = Vec::new();
    loop {
        let ctx = build_context(spec, steps, pairing, subject, job);
        let mut moved = false;
        for (i, spec_step) in spec.steps.iter().enumerate() {
            let Some(j) = pairing.get(i).copied().flatten() else {
                continue;
            };
            if steps[j].status != StepStatus::Pending {
                continue;
            }
            let next = match eval_ready_when(&spec_step.ready_when, &ctx) {
                Some(true) => Some(StepStatus::Ready),
                Some(false) | None => (refs_all_terminal(spec, steps, pairing, i)
                    && !predicate_refs_job_metadata(&spec_step.ready_when))
                .then_some(StepStatus::Skipped),
            };
            if let Some(status) = next {
                steps[j].status = status;
                // JOB indices, not spec indices: callers persist
                // `steps[i]` and emit its `step.updated`.
                changed.push(j);
                moved = true;
            }
        }
        if !moved {
            break;
        }
    }
    changed
}

/// One move [`reevaluate`] would make on a packet as it stands now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwedMove {
    /// Index into the packet's own steps.
    pub step: usize,
    /// `Ready`, or `Skipped` for a branch that can no longer be taken.
    pub to: StepStatus,
    pub ready_when: String,
}

/// PURE: every move [`reevaluate`] would make on these steps, made on a
/// copy of them and written nowhere. The readiness sweep's one judge
/// (backlog 7d75ba8f): it asked [`read_step`] which predicates hold, so
/// it saw a lost promotion and never a lost SKIP, and certified a clean
/// zero over a packet the engine still owed a move.
pub fn moves_owed(
    spec: &WorkflowSpec,
    steps: &[Step],
    subject: &Subject,
    job_metadata: &serde_json::Value,
) -> Vec<OwedMove> {
    let view = packet_view(job_metadata);
    owed_by(spec, steps, &pair_steps(spec, steps), subject, &view)
}

/// [`moves_owed`] for the steps a station frame admitted (backlog
/// 71bfc9f7): what [`reevaluate_station_frame`] would move, on a copy.
pub fn frame_moves_owed(
    job: &Job,
    frame: &crate::station_frames::StationFrame,
    spec: &WorkflowSpec,
    steps: &[Step],
) -> Result<Vec<OwedMove>, FrameReadinessError> {
    let pairing = pair_frame(job, frame, spec, steps)?;
    let view = frame_view(job, frame, steps);
    Ok(owed_by(spec, steps, &pairing, &job.subject, &view))
}

fn owed_by(
    spec: &WorkflowSpec,
    steps: &[Step],
    pairing: &[Option<usize>],
    subject: &Subject,
    view: &serde_json::Value,
) -> Vec<OwedMove> {
    let mut judged = steps.to_vec();
    advance(spec, &mut judged, pairing, subject, view)
        .into_iter()
        .map(|step| OwedMove {
            step,
            to: judged[step].status,
            ready_when: pairing
                .iter()
                .position(|p| *p == Some(step))
                .map(|i| spec.steps[i].ready_when.clone())
                .unwrap_or_default(),
        })
        .collect()
}

/// What a packet's protocol says about ONE of its steps, read against
/// the packet as stored (backlog 570e72bd).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtocolReading {
    /// No spec step pairs with this step, so no predicate describes it.
    Unpaired,
    /// Its `ready_when` holds.
    Holds { ready_when: String },
    /// Its `ready_when` does not hold — false, or not yet evaluable (a
    /// metadata key nothing has written), which is the answer the
    /// engine acts on too.
    Waits { ready_when: String },
}

/// PURE: read step `step_id`'s own `ready_when` against the packet as
/// stored — the same pairing ([`pair_steps`]), context
/// ([`build_context`]) and evaluation [`reevaluate`] uses, so a hand
/// write is judged by exactly the predicate the engine opens the step
/// by. The step API's gate read only `blocked_by`, the edge list drawn
/// FROM the predicate, which cannot see a `job.metadata` clause: a
/// terminal waiting on `steps.review.done AND job.metadata.merged =
/// "true"` was completable by hand the moment review was done.
pub fn read_step(
    spec: &WorkflowSpec,
    steps: &[Step],
    subject: &Subject,
    job_metadata: &serde_json::Value,
    step_id: &boss_core::job::StepId,
) -> ProtocolReading {
    let pairing = pair_steps(spec, steps);
    let ctx = build_context(spec, steps, &pairing, subject, &packet_view(job_metadata));
    read_paired(spec, steps, &pairing, &ctx, step_id)
}

fn read_paired(
    spec: &WorkflowSpec,
    steps: &[Step],
    pairing: &[Option<usize>],
    ctx: &serde_json::Value,
    step_id: &StepId,
) -> ProtocolReading {
    let Some(spec_step) = steps
        .iter()
        .position(|s| &s.id == step_id)
        .and_then(|j| pairing.iter().position(|p| *p == Some(j)))
        .and_then(|i| spec.steps.get(i))
    else {
        return ProtocolReading::Unpaired;
    };
    let ready_when = spec_step.ready_when.clone();
    match eval_ready_when(&ready_when, ctx) {
        Some(true) => ProtocolReading::Holds { ready_when },
        _ => ProtocolReading::Waits { ready_when },
    }
}

/// If the step has an `authority_role`, surface it in metadata so the
/// sign-off gate in `boss-jobs::http::update_step` can enforce it.
///
/// A re-pin compares what this writes for two versions of one step
/// (through [`materialize_steps_at`], in `repin::plan`): a key that
/// differs is one it moves on a step not yet finished (1e973965).
pub(crate) fn merge_metadata(defaults: &serde_json::Value, step: &StepSpec) -> serde_json::Value {
    let mut merged = match defaults {
        serde_json::Value::Object(_) => defaults.clone(),
        _ => serde_json::Value::Object(serde_json::Map::new()),
    };
    if let serde_json::Value::Object(m) = &mut merged {
        // The declaration comes from the schema, never metadata_defaults.
        m.remove(crate::credential_executor::KEY);
        m.remove(crate::eligibility::WORKFLOW_KEY);
        if !step.eligibility.is_empty() {
            m.insert(
                crate::eligibility::WORKFLOW_KEY.into(),
                serde_json::json!(step.eligibility),
            );
        }
        // Only a PRINCIPAL is the credential door's (design f623e425): an
        // executor KIND (`role:`/`model:`/`equipment:`, factory taxonomy
        // M3) projected here would admit no caller at all.
        if let Some(executor) = step
            .executor
            .as_ref()
            .filter(|e| !crate::step_executor::names_a_kind(e))
        {
            m.insert(
                crate::credential_executor::KEY.into(),
                serde_json::Value::String(executor.clone()),
            );
        }
    }
    // The placement keys are DERIVED from the step's one audience
    // declaration (`selectors()`; the legacy `authority_role` when it
    // declares none — today's behaviour unchanged). `authority_role`
    // is what the assignment query's role arm and every projected
    // `q.<role>.<kind>` station read; `station` is new and readable by
    // any station predicate through `step.metadata_equals`; the
    // audience itself rides beside them so the projection can be
    // checked against its source on the packet (f5ebd2e1 car 1).
    let selectors = step.selectors();
    if let (Some(role), serde_json::Value::Object(m)) = (&selectors.authority_role, &mut merged) {
        m.insert(
            "authority_role".to_string(),
            serde_json::Value::String(role.clone()),
        );
    }
    if let (Some(station), serde_json::Value::Object(m)) = (&selectors.station, &mut merged) {
        m.insert(
            "station".to_string(),
            serde_json::Value::String(station.clone()),
        );
    }
    if let (Some(audience), serde_json::Value::Object(m)) = (&step.audience, &mut merged)
        && let Ok(value) = serde_json::to_value(audience)
    {
        m.insert("audience".to_string(), value);
    }
    // Surfaced the same way `authority_role` is, because the
    // dispatcher reads the materialized STEP, never the spec — it is
    // reacting to an event and has no workflow row in hand.
    if let (Some(claimable), serde_json::Value::Object(m)) = (step.claimable, &mut merged) {
        m.insert("claimable".to_string(), serde_json::Value::Bool(claimable));
    }
    // HOW an agent runs it, the same way: the one block, four plain
    // keys (`agent_spec::projection`), so a station's
    // `step.metadata_equals` and the claim door read the packet
    // (c87fb59b car 1). A step with no block writes none of them.
    if let (Some(agent), serde_json::Value::Object(m)) = (&step.agent, &mut merged) {
        for (key, value) in crate::agent_spec::projection(agent) {
            m.insert(key.to_string(), value);
        }
    }
    merged
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum WorkflowError {
    #[error("workflow holder coverage unavailable: {0}")]
    CoverageUnavailable(String),
    /// The spec names a station (a `station` audience or an `owner`) and
    /// the door holds no station roster to judge it against — 503, never
    /// a pass (backlog e9bb77b3).
    #[error("station registry unavailable: {0}")]
    StationsUnavailable(String),
    #[error("job kind not found: {0}")]
    NotFound(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("invalid spec: {0}")]
    Invalid(String),
    /// The spec failed the viability lint and so may not occupy the
    /// ACTIVE slot. Carries every problem so the HTTP surface can
    /// hand the editor the same `{step, reason, message}` list
    /// `POST /api/workflows/_validate` returns. Distinct from
    /// `Invalid` because it maps to 422 (semantically well-formed,
    /// operationally unrunnable), not 400.
    #[error("workflow is not viable: {}", .0.iter().map(|e| e.to_string()).collect::<Vec<_>>().join("; "))]
    Unviable(Vec<crate::workflow_lint::WorkflowLintError>),
    #[error("storage error: {0}")]
    Storage(String),
}

// ---------------------------------------------------------------------------
// Port
// ---------------------------------------------------------------------------

/// A caller's last word on a publish, asked by the adapter inside the
/// write that flips the row: `(baseline rows, candidate)`. The baseline
/// rows are every kind's active row or, for a kind with none active, the
/// row it last published (retired) — [`crate::publish_passkey::baselines`],
/// read under the lock the flip holds, so a kind retired out of the live
/// set is not mistaken for one that never published (review R2 of car
/// 8715776d). The candidate is the row about to go live. An `Err`
/// refuses the publish and nothing flips. See
/// [`WorkflowRegistry::publish_guarded`].
///
/// ASYNC, AND ASKED INSIDE THE PASSKEY-EDGES FENCE (review R3 of car
/// 8715776d). The passkey judge also reads the dispatcher's rule graph,
/// and a graph read BEFORE the write was a snapshot a concurrent rule
/// publish could outdate: add parent -> protected-child after the read,
/// and the publish wrote the parent unsigned though it was protected by
/// the time it committed. So the guard reads what it needs itself, and
/// the Postgres adapter calls it holding the lock every rule write into
/// that graph takes (`passkey_edges_fence`) — no rule write commits
/// between the guard's read and the flip.
pub type PublishGuard<'a> =
    &'a (dyn Fn(Vec<WorkflowSpec>, WorkflowSpec) -> PublishVerdict + Send + Sync);

/// What a [`PublishGuard`] answers, once it has read what it needs. It
/// owns what it reads with, so the guard's borrow and its answer need
/// no shared lifetime.
pub type PublishVerdict = futures::future::BoxFuture<'static, Result<(), WorkflowError>>;

/// The guard that admits every publish — what `publish` and
/// `publish_authored` ask, so the seed and the tests keep their meaning.
pub fn no_guard(_: Vec<WorkflowSpec>, _: WorkflowSpec) -> PublishVerdict {
    Box::pin(async { Ok(()) })
}

pub trait WorkflowSelectionRows {
    fn rows(&self) -> &[WorkflowSpec];
    /// Historical protocol bodies consumed by a pinned packet, read while
    /// this same guard still excludes their actual writers.
    fn version(&self, _kind: &str, _version: i32) -> Option<&WorkflowSpec> {
        None
    }
}

struct LockedWorkflowSelectionRows<'a> {
    _guard: std::sync::MutexGuard<'a, HashMap<(String, i32), WorkflowSpec>>,
    active: Vec<WorkflowSpec>,
}

impl WorkflowSelectionRows for LockedWorkflowSelectionRows<'_> {
    fn rows(&self) -> &[WorkflowSpec] {
        &self.active
    }
    fn version(&self, kind: &str, version: i32) -> Option<&WorkflowSpec> {
        self._guard.get(&(kind.to_owned(), version))
    }
}

/// The `workflows.created_by` of a row the boot seed wrote — the one
/// value that lets the next boot publish the code default over it.
pub const BOOTSTRAP_AUTHOR: &str = "bootstrap";

/// Who wrote one protocol row: `workflows.created_by`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RowAuthor {
    pub kind: String,
    pub version: i32,
    pub created_by: String,
}

#[async_trait]
pub trait WorkflowRegistry: Send + Sync {
    /// Nonblocking acquisition of the same actual writer owner. None means
    /// contention; consumers release partial owners before awaiting a retry.
    fn try_lock_active_selection_rows(
        &self,
    ) -> Result<Option<Box<dyn WorkflowSelectionRows + '_>>, crate::port::JobsError> {
        Err(crate::port::JobsError::Storage(
            "workflow adapter has no nonblocking selection fence".into(),
        ))
    }
    /// Acquire the actual local writer guard before any selection effects.
    fn lock_active_selection_rows(
        &self,
    ) -> Result<Box<dyn WorkflowSelectionRows + '_>, crate::port::JobsError> {
        Err(crate::port::JobsError::Storage(
            "workflow adapter has no local selection fence".into(),
        ))
    }
    /// Return the currently-active spec for `kind`, or NotFound if
    /// no active row exists.
    async fn get_active(&self, kind: &str) -> Result<WorkflowSpec, WorkflowError>;

    /// Return a specific historical version. Version 0 is reserved
    /// as "latest active."
    ///
    /// NO STATUS FILTER, by decision (backlog ce8b7d66 — an engineering
    /// call on the build; design d8771dec set only when an experiment
    /// starts): a DRAFT row is served too, because experiment admission
    /// reads its `candidate_version` here, and a candidate is a draft
    /// until a promote publishes it. The guard sits at the two doors
    /// that pin, not in this read: putting a split onto an unpublished
    /// version in force takes Publish on `workflow` (the job write
    /// doors, `refuse_an_unpublished_arm_without_publish`), and `boss
    /// job convert --to vN` refuses a draft target outright.
    /// `get_version_serves_a_draft` (both adapters) pins this read.
    async fn get_version(&self, kind: &str, version: i32) -> Result<WorkflowSpec, WorkflowError>;

    /// The rows of these exact `(kind, version)` pins, in the pins' order,
    /// each as [`Self::get_version`] serves it. A pin no row answers is left
    /// out; any other failure refuses the whole read. The default asks once
    /// per pin; Postgres asks once (backlog 312c9917: a station pull reads
    /// about 48 pins inside one deadline).
    async fn get_versions(
        &self,
        pins: &std::collections::BTreeSet<(String, i32)>,
    ) -> Result<Vec<WorkflowSpec>, WorkflowError> {
        let mut specs = Vec::with_capacity(pins.len());
        for (kind, version) in pins {
            match self.get_version(kind, *version).await {
                Ok(spec) => specs.push(spec),
                Err(WorkflowError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(specs)
    }

    /// List every active spec, optionally filtered by category, ordered
    /// by kind in byte order on every adapter.
    async fn list_active(&self, category: Option<&str>)
    -> Result<Vec<WorkflowSpec>, WorkflowError>;

    /// Every version of a single kind, oldest first. Includes drafts
    /// and retired rows.
    async fn list_versions(&self, kind: &str) -> Result<Vec<WorkflowSpec>, WorkflowError>;

    /// Every kind this registry has ever held a row of, any status,
    /// sorted byte for byte — what the recovery export walks
    /// (`crate::registry_export`, backlog c26aacaa), so a kind an
    /// operator RETIRED, which `list_active` cannot see, is exported
    /// with the rest. An adapter that cannot enumerate refuses rather
    /// than answering a short list: a short export reads as complete.
    async fn lineage_names(&self) -> Result<Vec<String>, WorkflowError> {
        Err(WorkflowError::Storage(
            "workflow adapter cannot enumerate its lineages".into(),
        ))
    }

    /// Who wrote every row this registry holds, by kind in byte order,
    /// then version — what the recovery export carries beside the rows
    /// (backlog 3a46c89b). It is a read of its own because
    /// `created_by` is not part of a protocol's declaration, and it has
    /// to be carried because [`Self::bootstrap_reconcile`] reads it at
    /// every boot: a row that reads [`BOOTSTRAP_AUTHOR`] has the code
    /// default published over it. An adapter that cannot answer
    /// refuses rather than answering a short list.
    async fn row_authors(&self) -> Result<Vec<RowAuthor>, WorkflowError> {
        Err(WorkflowError::Storage(
            "workflow adapter cannot name the authors of its rows".into(),
        ))
    }

    /// Every kind's passkey BASELINE ([`crate::publish_passkey::baselines`])
    /// read OUTSIDE a publish — what `GET /api/workflows/{kind}/passkey`
    /// judges (backlog 5af64799). A publish still judges the rows it reads
    /// under its own lock; this is the same rule asked ahead of it. The
    /// default walks every lineage's versions; an adapter with a cheaper
    /// read overrides it.
    async fn passkey_baseline_rows(&self) -> Result<Vec<WorkflowSpec>, WorkflowError> {
        let mut rows = Vec::new();
        for kind in self.lineage_names().await? {
            rows.extend(self.list_versions(&kind).await?);
        }
        Ok(crate::publish_passkey::baselines(rows.iter()))
    }

    /// Append a new version with `status = Draft`, numbered one above
    /// every version this kind has SPENT — its live rows and every
    /// draft ever discarded — so a number, once handed out, names one
    /// protocol forever (backlog ce8b7d66: MAX over the live rows alone
    /// reused a discarded draft's number, re-pointing any packet pinned
    /// to it). A kind with no history starts at 1.
    /// Returns the stored spec (with its assigned version + created_at).
    ///
    /// Every write method takes `actor` + `now` because under 3P a
    /// registry write IS a network configuration change
    /// (protocol-policy-publish.md, Constraints): the adapter builds
    /// the corresponding event via `events::workflow_registry_event`
    /// and records it atomically with the row — the caller supplies
    /// the who (session actor, or a named automation) and the when
    /// (clock-routed, never wallclock in production paths).
    async fn create_draft(
        &self,
        spec: WorkflowSpec,
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
    ) -> Result<WorkflowSpec, WorkflowError>;

    /// Flip the latest draft row of this kind to active and any
    /// previous active row to retired. Transactional; records
    /// `jobs.kind.published` (payload = the promoted spec) with the
    /// row flips.
    async fn publish(
        &self,
        kind: &str,
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
    ) -> Result<WorkflowSpec, WorkflowError> {
        self.publish_guarded(kind, &no_guard, actor, now).await
    }

    /// [`Self::publish`], with the caller's [`PublishGuard`] asked INSIDE
    /// the write — after the draft and the active rows are read under
    /// the lock the flip holds, before anything flips — so what it judges
    /// is exactly what the publish replaces and promotes (backlog
    /// a4b57aca: the passkey rule judges the LIVE row, and a judgement
    /// made before the lock could be raced by another publish or draft).
    async fn publish_guarded(
        &self,
        kind: &str,
        guard: PublishGuard<'_>,
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
    ) -> Result<WorkflowSpec, WorkflowError>;

    /// Flip the active row of this kind to retired. Idempotent if
    /// already retired — and silent then too: only a write that
    /// touched a row records `jobs.kind.retired` (payload = the
    /// retired spec).
    async fn retire(
        &self,
        kind: &str,
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
    ) -> Result<(), WorkflowError>;

    /// Delete a DRAFT row outright. A draft admitted nothing, so it is
    /// pre-history and may be removed; an active or retired version IS
    /// history and refuses with `Conflict` (ebd7bb70 — the publish
    /// guard demanded "resolve that draft first" while no verb or
    /// route could, and the actual resolution was a raw psql DELETE
    /// the classifier rightly blocks). Records
    /// `jobs.kind.draft_discarded` iff a row was removed; a missing
    /// row is `NotFound` so a typo cannot read as success. The
    /// discarded number stays SPENT — no later allocation reuses it —
    /// and a draft any packet is pinned to is refused with `Conflict`
    /// (backlog ce8b7d66). The HTTP route asks the jobs port
    /// (`JobsRepository::jobs_pinned_to_workflow`) first, so an adapter
    /// that cannot see jobs still refuses; the Pg adapter asks again
    /// inside the discard's own transaction, under a lock on the row,
    /// and that answer decides. The in-memory adapter asks the jobs
    /// store it was handed (`InMemoryWorkflows::with_packets`), and
    /// the adapters-agree suite holds both to the refusal (be459ab9).
    /// An admission racing the discard is ordered by the same lock:
    /// counted if it locked the row first, refused `VersionDiscarded`
    /// if it waited (part 4; see `JobsRepository::create_job_with_steps_at`).
    async fn discard_draft(
        &self,
        kind: &str,
        version: i32,
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
    ) -> Result<(), WorkflowError>;

    /// Set a DRAFT that met traffic and lost to `Rejected` (backlog
    /// 50ded63d). The discard refuses a draft a packet is pinned to,
    /// rightly — the packet runs that text — so before this an
    /// experiment's losing candidate stayed a draft forever: publish
    /// would promote it (it takes the newest draft and no body), and
    /// `boss workflow publish` refused every later spec because a
    /// draft that was not its own existed. A rejected row keeps its
    /// text and its number, is served by `get_version`, and is never
    /// promoted: `publish` takes only a `Draft`.
    ///
    /// For that case and no other. An active or retired row is history
    /// and refuses `Conflict`; a missing row is `NotFound`; a draft no
    /// packet is pinned to admitted nothing and refuses `Conflict`
    /// naming the discard, its resolution — so `rejected` always means
    /// "packets ran it and it lost", never a guess at an author's
    /// intent. Rejecting a rejected row is a silent no-op, like a
    /// second retire. Records `jobs.kind.draft_rejected` (payload =
    /// the rejected spec) iff a row flipped. Pins are counted under
    /// the same hold the flip takes, as the discard counts them.
    async fn reject_draft(
        &self,
        kind: &str,
        version: i32,
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
    ) -> Result<(), WorkflowError>;

    /// Look up the active spec and materialize its step DAG against
    /// the given subject. Default impl fetches + delegates to the
    /// pure `materialize_steps` helper; adapters can override if a
    /// smarter path is available.
    ///
    /// The closure must be `Send` so the returned future is `Send`
    /// across the async trait boundary. Callers that need non-`Send`
    /// counters (e.g. the sim) call `materialize_steps` directly on
    /// a spec they fetched separately.
    async fn materialize_steps_for_kind(
        &self,
        kind: &str,
        subject: &Subject,
        job_id: JobId,
        job_metadata: &serde_json::Value,
        step_ids: &mut (dyn FnMut() -> StepId + Send),
    ) -> Result<Vec<Step>, WorkflowError> {
        let spec = self.get_active(kind).await?;
        Ok(materialize_steps(
            &spec,
            subject,
            job_id,
            job_metadata,
            step_ids,
        ))
    }

    /// Single-shot create + publish, used by the `workflow-publish`
    /// StepType's dispatch path inside `boss-jobs-api::update_step`.
    /// The meta-Job that authored the spec passes its own id as
    /// `authoring_job_id`; the row stamps `created_by =
    /// "job-{authoring_job_id}"` so the bootstrap reconciler
    /// preserves the row going forward (`created_by != 'bootstrap'`
    /// → operator-owned).
    ///
    /// Semantics, in one transaction:
    /// - Compute `next_version = max(version) + 1`, or 1 if no
    ///   prior rows for this kind.
    /// - INSERT the spec at that version with `status='active'`.
    /// - UPDATE any previously-active row of the same kind to
    ///   `status='retired'`.
    ///
    /// Returns the published spec with `version` + `created_at`
    /// reflecting the durable row. Records `jobs.kind.published`
    /// (payload = the promoted spec) in the same transaction — the
    /// step-update path that dispatches here no longer emits its own
    /// copy. See `docs/architecture-decisions.md` §Jobs, Workflows,
    /// Steps.
    async fn publish_authored(
        &self,
        spec: WorkflowSpec,
        authoring_job_id: JobId,
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
    ) -> Result<WorkflowSpec, WorkflowError> {
        self.publish_authored_guarded(spec, authoring_job_id, &no_guard, actor, now)
            .await
    }

    /// [`Self::publish_authored`], with the guard asked inside the write
    /// as [`Self::publish_guarded`] asks it; the candidate it judges is
    /// the authored spec.
    async fn publish_authored_guarded(
        &self,
        spec: WorkflowSpec,
        authoring_job_id: JobId,
        guard: PublishGuard<'_>,
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
    ) -> Result<WorkflowSpec, WorkflowError>;

    /// Insert version 1 only when this kind has never existed. An equal
    /// active incumbent is returned unchanged, with its original provenance
    /// and no event; different, draft, retired or discarded history refuses.
    /// The absence check and insertion are one atomic adapter operation.
    async fn publish_authored_if_absent(
        &self,
        _spec: WorkflowSpec,
        _authoring_job_id: JobId,
        _actor: &boss_core::actor::ActorId,
        _now: DateTime<Utc>,
    ) -> Result<WorkflowSpec, WorkflowError> {
        Err(WorkflowError::Storage(
            "workflow adapter does not support conditional publication".into(),
        ))
    }

    /// Reconcile the active rows in the registry against a set of
    /// platform-supplied defaults. For each default:
    ///
    /// - No row exists for `kind` → insert as version 1, active,
    ///   `created_by = 'bootstrap'`. Counted as `inserted`.
    /// - Active row exists, `created_by = 'bootstrap'`, body
    ///   drifted from the default (label / category /
    ///   subject_kinds / steps / metadata_schema /
    ///   entitlements / metadata / on_complete_create / owning_team) → upsert in
    ///   place, restamping `created_by = 'bootstrap'`. Counted as
    ///   `refreshed`. The version + created_at are preserved so a
    ///   bootstrap fixup never reads as a publish event.
    /// - Active row exists, `created_by != 'bootstrap'` → preserve
    ///   untouched. Counted as `preserved`.
    /// - Active row exists, `created_by = 'bootstrap'`, no drift →
    ///   no write. Counted as `unchanged`.
    ///
    /// Same semantic shape as `boss_policy_client::PolicyRepository::
    /// bootstrap_reconcile`. Used by
    /// `boss-jobs-api`'s startup loop to upsert `platform_workflows()`
    /// — including `workflow-design`, the meta-kind that owns the
    /// design / review / publish workflow for every other kind in
    /// the registry.
    ///
    /// Records `jobs.kind.published` per inserted/republished row;
    /// preserved and unchanged rows write nothing and record
    /// nothing (rows_affected > 0 means event).
    async fn bootstrap_reconcile(
        &self,
        defaults: &[WorkflowSpec],
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
    ) -> Result<KindReconcileStats, WorkflowError>;
}

/// Result of a `bootstrap_reconcile` call. Counts each branch so
/// the service log records how much drift was healed on this boot.
/// Same shape as `boss_policy_client::ReconcileStats`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KindReconcileStats {
    /// New rows inserted as `created_by = 'bootstrap'`.
    pub inserted: usize,
    /// Bootstrap-owned rows whose body drifted from the default and
    /// were republished as a NEW version. Never an in-place rewrite:
    /// a Job pins the version it opened under, so mutating a live
    /// version's body re-points every in-flight Job at a spec it never
    /// agreed to.
    pub republished: usize,
    /// Operator-edited rows left untouched
    /// (`created_by != 'bootstrap'`).
    pub preserved: usize,
    /// Bootstrap-owned rows already matching the default — no
    /// write.
    pub unchanged: usize,
    /// Defaults refused by the viability lint, or because a station would
    /// admit without a default duty — never written, never
    /// activated. A shipped seed landing here is a code bug (the
    /// `every_shipped_platform_seed_is_viable` test exists to keep
    /// this at zero); the reconcile still completes for the rest so
    /// one bad default can't strand the whole platform set.
    pub rejected: usize,
}

/// Both adapters' log line for a default the duty gate refused.
fn refuse_default_for_duties(default: &WorkflowSpec, why: &str) {
    tracing::error!(
        kind = %default.kind,
        problems = why,
        "platform Workflow default would leave a station without a default admission duty — \
         refusing to seed it"
    );
}

/// Helper: returns true iff every body field that bootstrap
/// reconcile cares about matches between `existing` and `default`.
/// Fields excluded from the comparison: `kind` (key), `version`
/// (preserved), `status` (always `Active` post-reconcile),
/// `created_at` (preserved), `description` (cosmetic — change in
/// description alone shouldn't trigger a refresh write),
/// `authoring_job_id` (the bootstrap-side default doesn't carry
/// one).
fn kind_body_matches(existing: &WorkflowSpec, default: &WorkflowSpec) -> bool {
    existing.label == default.label
        && existing.category == default.category
        && existing.subject_kinds == default.subject_kinds
        && existing.steps == default.steps
        && existing.metadata_schema == default.metadata_schema
        && existing.entitlements == default.entitlements
        && existing.metadata == default.metadata
        && existing.on_complete_create == default.on_complete_create
        && existing.owning_team == default.owning_team
}

/// Runtime publication has external holder evidence; fixtures explicitly
/// opt into unjudged setup. No HTTP request can choose this capability.
#[derive(Clone, Default)]
enum PublicationCoverage {
    #[default]
    Unconfigured,
    Runtime(Arc<dyn boss_policy_client::coverage::CoverageSnapshotSource>),
    Fixture,
    TrustedBootstrap,
}

impl PublicationCoverage {
    async fn read(
        &self,
    ) -> Result<Option<boss_policy_client::coverage::CoverageSnapshot>, WorkflowError> {
        match self {
            Self::Unconfigured => Err(WorkflowError::CoverageUnavailable(
                "runtime workflow publication has no coverage snapshot source".into(),
            )),
            Self::Runtime(source) => {
                let snapshot = source
                    .snapshot()
                    .await
                    .map_err(WorkflowError::CoverageUnavailable)?;
                snapshot
                    .validate()
                    .map_err(WorkflowError::CoverageUnavailable)?;
                Ok(Some(snapshot))
            }
            Self::Fixture | Self::TrustedBootstrap => Ok(None),
        }
    }

    /// Whether a publish under this mode must judge a spec's station
    /// references against a roster it actually read (backlog e9bb77b3).
    /// The trusted seed and an explicit fixture need not: the platform
    /// seed publishes its workflows BEFORE it seeds its stations, and its
    /// bundle's owners are pinned against its own station bundle by
    /// tests/station_tree.rs. Every other mode is a runtime door.
    fn requires_stations(&self) -> bool {
        !matches!(self, Self::Fixture | Self::TrustedBootstrap)
    }
}

/// What a publish door judges a spec's station references against
/// (backlog e9bb77b3): the station rows it read, nothing (a trusted seed
/// or a fixture with no roster wired), or why it could not read them.
pub(crate) enum StationRoster {
    Unjudged,
    Rows(Vec<crate::stations::StationSpec>),
    Unavailable(String),
}

/// Every version of `kind` that went live: `went_live_in` over rows in
/// memory.
fn went_live<'a>(
    rows: impl IntoIterator<Item = &'a WorkflowSpec>,
    kind: &str,
) -> Vec<WorkflowSpec> {
    rows.into_iter()
        .filter(|row| row.kind == kind && row.status != WorkflowStatus::Draft)
        .cloned()
        .collect()
}

impl StationRoster {
    /// An unreadable roster refuses a spec that names a station.
    fn for_spec(
        &self,
        spec: &WorkflowSpec,
    ) -> Result<Option<&[crate::stations::StationSpec]>, WorkflowError> {
        match self {
            Self::Rows(rows) => Ok(Some(rows)),
            Self::Unavailable(why) if crate::workflow_lint::names_a_station(spec) => {
                Err(WorkflowError::StationsUnavailable(format!(
                    "`{}` names a station, and the station roster could not be read to judge \
                     it: {why}",
                    spec.kind
                )))
            }
            Self::Unjudged | Self::Unavailable(_) => Ok(None),
        }
    }

    pub(crate) fn gate(&self, spec: &WorkflowSpec) -> Result<(), WorkflowError> {
        let judged = match self.for_spec(spec)? {
            Some(rows) => crate::workflow_lint::gate_active_at(spec, rows),
            None => crate::workflow_lint::gate_active(spec),
        };
        judged.map_err(WorkflowError::Unviable)
    }

    fn gate_viability(&self, spec: &WorkflowSpec) -> Result<(), WorkflowError> {
        crate::workflow_lint::gate_viability_at(spec, self.for_spec(spec)?)
            .map_err(WorkflowError::Unviable)
    }

    /// The parents of the active stations admitting with `kind`, each with
    /// those children's stable ids: who must accept a changed contract.
    fn admitting_parents(&self, kind: &str) -> BTreeMap<String, Vec<String>> {
        let mut parents = BTreeMap::<String, Vec<String>>::new();
        for row in self.admitting_rows(kind) {
            if let (Some(parent), Some(child)) = (row.parent.as_deref(), row.id.as_deref()) {
                parents
                    .entry(parent.to_owned())
                    .or_default()
                    .push(child.to_owned());
            }
        }
        parents
    }

    /// The active stations admitting with `kind`, by stable id: whose own
    /// live `return` rows name outcomes of its contract (aae79d4d).
    fn admitting_stations(&self, kind: &str) -> Vec<String> {
        self.admitting_rows(kind)
            .into_iter()
            .filter_map(|row| row.id.clone())
            .collect()
    }

    /// The rows of the active stations admitting with `kind`, by
    /// [`crate::stations::StationSpec::admission_kind`], for their parent's
    /// acceptance as much as for their own routes (backlog d2dd1fe0: the
    /// two readers each filtered the roster, and only one knew that a
    /// station may be on the default).
    fn admitting_rows(&self, kind: &str) -> Vec<&crate::stations::StationSpec> {
        let Self::Rows(rows) = self else {
            return Vec::new();
        };
        crate::station_tree::tree_rows(rows)
            .into_iter()
            .filter(|row| row.admission_kind() == Some(kind))
            .collect()
    }

    /// A STATION'S OWN PROTOCOL KEEPS THE DEFAULT'S DUTIES (design 187ab077
    /// D1/D4, backlog f141e0c4): whether `candidate`, going live among the
    /// `active` protocols, leaves a station admitting without one. The
    /// judgment is the station doors' own (`stations::judge_admission`).
    fn gate_admission_duties(
        &self,
        active: &[WorkflowSpec],
        candidate: &WorkflowSpec,
    ) -> Result<(), WorkflowError> {
        if !admission_duties_apply(active, candidate) {
            return Ok(());
        }
        let rows = match self {
            Self::Rows(rows) => rows,
            Self::Unjudged => return Ok(()),
            Self::Unavailable(why) => {
                return Err(WorkflowError::StationsUnavailable(format!(
                    "`{}` is judged against the stations that declare an admission protocol, and \
                     the station roster could not be read: {why}",
                    candidate.kind
                )));
            }
        };
        let dropped = crate::stations::admission_duties_dropped_by(candidate, rows, active);
        if dropped.is_empty() {
            return Ok(());
        }
        Err(WorkflowError::Conflict(
            dropped
                .iter()
                .map(|problem| problem.reason.clone())
                .collect::<Vec<_>>()
                .join("; "),
        ))
    }

    /// The stations whose live routes a changed contract of `kind` is
    /// judged against: every admitting parent, and the stations that
    /// return the contract themselves.
    fn routes_to_read(&self, kind: &str) -> std::collections::BTreeSet<String> {
        self.admitting_parents(kind)
            .into_keys()
            .chain(self.admitting_stations(kind))
            .collect()
    }

    /// A LIVE ROW KEEPS ITS OUTCOME (design a46cd727 point 2, aae79d4d):
    /// why contract `next` of `kind` cannot go live while a station that
    /// admits with it returns, by a live `return` row of its own, an
    /// outcome `next` lacks. A route set that could not be read is such a
    /// reason, never an absence.
    fn live_row_losing_its_outcome(
        &self,
        kind: &str,
        next: &crate::station_returns::ReturnContract,
        routes: &ParentRoutes,
    ) -> Option<String> {
        let kept = |named: &str| next.outcomes.iter().any(|own| own.outcome == named);
        self.admitting_stations(kind)
            .into_iter()
            .find_map(|station| match routes.get(&station) {
                Some(Ok(live)) => live.as_ref()?.1.return_row_without(kept),
                Some(Err(why)) => Some(format!(
                    "the live routes of `{station}` could not be read: {why}"
                )),
                None => Some(format!("the live routes of `{station}` were not read")),
            })
    }

    /// A publication may change the station's internals while the parent
    /// still sees the same versioned interface (ac03ddee D9).
    /// These baselines have already been read under the publication fence,
    /// and `routes` holds the admitting parents' live route sets read
    /// under it too: a changed interface is accepted when EVERY admitting
    /// parent's live routes route every outcome of the new contract from
    /// its children (aae79d4d, build point 4; backlog d2dd1fe0). An
    /// accepted change answers which parents, route set versions and
    /// publications accepted it, for the publication's record (review
    /// 154383f8 F2). `published` is every version of the kind that went
    /// live: an outcome name keeps the fields it last guaranteed, whichever
    /// version that was (backlog c9627c3a).
    ///
    /// A FIRST contract asks them too (backlog a1c64196): until it is live
    /// the stations on the protocol return nothing, and from then on they
    /// return outcomes a parent with live routes must send somewhere. Only
    /// a parent that has published no routes is not asked. It routes
    /// nothing yet, and its first route set is judged against this contract.
    /// The platform seed asks no parent ([`Self::Unjudged`]): it runs at
    /// boot, before the stations it ships exist, and a refusal would stop
    /// the boot.
    fn gate_return_transition(
        &self,
        baselines: &[WorkflowSpec],
        published: &[WorkflowSpec],
        candidate: &WorkflowSpec,
        routes: &ParentRoutes,
    ) -> Result<Vec<ContractAcceptance>, WorkflowError> {
        use crate::station_returns::ReturnContract;

        let kind = &candidate.kind;
        let previous = baselines
            .iter()
            .find(|row| &row.kind == kind)
            .map(ReturnContract::read)
            .transpose()
            .map_err(|why| {
                WorkflowError::Conflict(format!(
                    "{kind} has an unreadable published return contract: {why}"
                ))
            })?
            .flatten();
        let next = ReturnContract::read(candidate).map_err(WorkflowError::Invalid)?;
        let next = match (&previous, next) {
            (None, None) => return Ok(Vec::new()),
            (Some(previous), None) => {
                return Err(WorkflowError::Conflict(format!(
                    "{kind} cannot remove the published return contract v{}",
                    previous.version
                )));
            }
            (_, Some(next)) => next,
        };
        match (&previous, self) {
            (Some(previous), _) => {
                if next.version == previous.version && next.same_interface(previous) {
                    return Ok(Vec::new());
                }
                if next.version <= previous.version {
                    return Err(WorkflowError::Conflict(format!(
                        "{kind} requires a return contract version greater than {} for this change",
                        previous.version
                    )));
                }
            }
            (None, Self::Unavailable(why)) => {
                return Err(WorkflowError::StationsUnavailable(format!(
                    "`{kind}` declares its first return contract, which the parents of the \
                     stations admitting with it route, and the station roster could not be read: \
                     {why}"
                )));
            }
            (None, _) => {}
        }

        let parents = self.admitting_parents(kind);

        // A live route set accepts outcome NAMES; the fields each outcome
        // guarantees are the rest of the contract the parent agreed to (D9
        // of design ac03ddee: "its outcomes and their required fields").
        // So a raise that keeps an outcome and drops one of its required
        // fields is not the parent's to accept by routes it published
        // before that contract existed, and stays refused as main refused
        // every raise (review 154383f8 F1). The road to withdraw a field
        // is a new outcome name, which the parent must then route. Added
        // fields and dropped outcomes weaken no guarantee.
        let live = baselines.iter().find(|row| &row.kind == kind);
        if live.is_some_and(|live| published.iter().all(|row| row.version != live.version)) {
            return Err(WorkflowError::Conflict(format!(
                "{kind} cannot be judged: its published versions were read without the live one"
            )));
        }
        if let Some((outcome, field)) = next.withdrawn_field(published).map_err(|why| {
            WorkflowError::Conflict(format!("{kind} has an unreadable return contract: {why}"))
        })? {
            let routed_by = if parents.is_empty() {
                "its parent".to_owned()
            } else {
                let ids: Vec<_> = parents.keys().map(|id| format!("`{id}`")).collect();
                format!("parent station {}", ids.join(", "))
            };
            return Err(WorkflowError::Conflict(format!(
                "{kind} return contract v{} withdraws required field `{field}` from \
                 outcome `{outcome}`, which is routed on by {routed_by}; withdraw it under a \
                 new outcome name the parent routes",
                next.version
            )));
        }

        // A changed interface waits for each parent's recorded routing
        // decision: its live route set, which may route a forthcoming
        // contract's outcomes before that contract is published
        // (`StationRouteSet::validate`).
        //
        // The shared default may be used by top-level stations alone, and
        // then no parent routes what it returns (backlog 57be6bf1). Only a
        // roster that LISTS such a user says so: one that was not read, or
        // that lists none, has no parent to name either, and is refused.
        let shared = kind == crate::station_frames::DEFAULT_ADMISSION_WORKFLOW;
        let top_level_only = shared && !self.admitting_stations(kind).is_empty();
        if previous.is_some() && parents.is_empty() && !top_level_only {
            return Err(WorkflowError::Conflict(format!(
                "{kind} return contract v{} requires parent acceptance and no admitting parent \
                 could be read",
                next.version
            )));
        }
        // THE DEFAULT IS SHARED (backlog d2dd1fe0): every station that
        // declares no protocol uses it, under parents that have published
        // no routes at all. Such a parent routes no outcome today, so a new
        // one takes nothing from it, and waiting for its first route set
        // would let any one of them hold every other's contract. It is
        // recorded as having no routes. A protocol a station names itself
        // still waits for its parent's first route set, but for its own
        // first contract: before that the station returned nothing at all.
        let mut accepted = Vec::new();
        let mut waiting = Vec::new();
        for (parent, children) in &parents {
            let live = routes.get(parent);
            if (shared || previous.is_none()) && matches!(live, Some(Ok(None))) {
                accepted.push(ContractAcceptance {
                    parent: parent.clone(),
                    children: children.clone(),
                    routes: None,
                });
                continue;
            }
            match parent_accepts(parent, children, &next, live) {
                Ok(by) => accepted.push(by),
                Err(why) => waiting.push(format!("parent station `{parent}`: {why}")),
            }
        }
        if !waiting.is_empty() {
            return Err(WorkflowError::Conflict(format!(
                "{kind} return contract v{} awaits acceptance by {}",
                next.version,
                waiting.join("; ")
            )));
        }
        // Its parents answer for the stations above; the rows the stations
        // themselves return by are judged beside them.
        match self.live_row_losing_its_outcome(kind, &next, routes) {
            None => Ok(accepted),
            Some(why) => Err(WorkflowError::Conflict(format!(
                "{kind} return contract v{} lacks an outcome: {why}",
                next.version
            ))),
        }
    }
}

/// Whether the default admission protocol's duties bind anything once
/// `candidate` is live: only while that default is live, or going live.
fn admission_duties_apply(active: &[WorkflowSpec], candidate: &WorkflowSpec) -> bool {
    active
        .iter()
        .chain([candidate])
        .any(|row| row.kind == crate::station_frames::DEFAULT_ADMISSION_WORKFLOW)
}

/// Each station's live route set as a publication read it, or why it
/// could not be read (aae79d4d). Which ones a publication reads:
/// [`StationRoster::routes_to_read`].
pub(crate) type ParentRoutes = BTreeMap<String, Result<Option<LiveRoutes>, String>>;

/// A live route set with the id of the publication event that made it
/// live, as `StationRegistry::live_routing` serves it.
pub(crate) type LiveRoutes = (uuid::Uuid, crate::station_routes::StationRouteSet);

/// One parent's answer to a raised return contract: the parent, the
/// admitting children, and the live route set that accepted it, or none
/// for a parent of the shared default, or of a protocol's first contract,
/// that has published no routes. Each
/// parent's is an entry of `_accepted_by` on the `jobs.kind.published`
/// event, as the frame pop pins `parent_route` (review 154383f8 F2).
/// Bounded by the roster: each admitting station is named once.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct ContractAcceptance {
    parent: String,
    children: Vec<String>,
    routes: Option<AcceptingRoutes>,
}

/// The route set version that accepted, and the publication event that
/// made it live.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct AcceptingRoutes {
    version: i32,
    publication: uuid::Uuid,
}

/// The publication event of a contract raise names what accepted it; a
/// publication that raised none is left as it was. `_accepted_by` rides
/// beside `_actor`: WorkflowSpec readers ignore unknown keys.
fn record_acceptance(
    mut event: boss_core::event::Event,
    accepted: &[ContractAcceptance],
) -> boss_core::event::Event {
    if let (false, Some(payload)) = (accepted.is_empty(), event.payload.as_object_mut()) {
        payload.insert(
            "_accepted_by".into(),
            serde_json::to_value(accepted).unwrap_or_default(),
        );
    }
    event
}

/// Whether `parent`'s live routes accept contract `next` from each of
/// `children`: every outcome of the new contract has a route. A route set
/// that cannot be read, or none published, accepts nothing.
fn parent_accepts(
    parent: &str,
    children: &[String],
    next: &crate::station_returns::ReturnContract,
    live: Option<&Result<Option<LiveRoutes>, String>>,
) -> Result<ContractAcceptance, String> {
    use crate::station_routes::ReturnRoute;

    let (publication, live) = match live {
        None => return Err("its live route set was not read".into()),
        Some(Err(why)) => return Err(format!("its live route set could not be read: {why}")),
        Some(Ok(None)) => return Err("it has no live route set".into()),
        Some(Ok(Some((publication, live)))) => (*publication, live),
    };
    for child in children {
        for outcome in &next.outcomes {
            if live.resolve_return(parent, child, &outcome.outcome)? == ReturnRoute::Unrouted {
                return Err(format!(
                    "its live route set v{} does not route outcome `{}` from child `{child}`",
                    live.version, outcome.outcome
                ));
            }
        }
    }
    Ok(ContractAcceptance {
        parent: parent.to_owned(),
        children: children.to_vec(),
        routes: Some(AcceptingRoutes {
            version: live.version,
            publication,
        }),
    })
}

fn gate_new_durable_declarations(spec: &WorkflowSpec) -> Result<(), WorkflowError> {
    let problems = crate::workflow_lint::new_durable_declaration_problems(spec);
    if problems.is_empty() {
        Ok(())
    } else {
        Err(WorkflowError::Unviable(problems))
    }
}

fn workflow_facts(spec: &WorkflowSpec) -> boss_policy_client::coverage::WorkflowFacts {
    boss_policy_client::coverage::WorkflowFacts {
        kind: spec.kind.clone(),
        status: Some("active".into()),
        steps: spec
            .steps
            .iter()
            .map(|s| boss_policy_client::coverage::StepFacts {
                title: s.title.clone(),
                authority_role: s.authority_role.clone(),
                sign_offs_required: s.sign_offs_required.clone(),
                assurance_required: s.assurance_required.map(|a| match a {
                    boss_core::job::Assurance::Session => "session".into(),
                    boss_core::job::Assurance::Presence => "presence".into(),
                }),
                audience: s
                    .audience
                    .as_ref()
                    .and_then(|a| serde_json::to_value(a).ok()),
            })
            .collect(),
    }
}

fn judge_publication(
    snapshot: Option<&boss_policy_client::coverage::CoverageSnapshot>,
    active: &[WorkflowSpec],
    candidate: &WorkflowSpec,
) -> Result<(), WorkflowError> {
    if let Some(snapshot) = snapshot {
        snapshot
            .judge_workflow(
                &active.iter().map(workflow_facts).collect::<Vec<_>>(),
                &workflow_facts(candidate),
            )
            .map_err(WorkflowError::Conflict)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// In-memory adapter
// ---------------------------------------------------------------------------

/// Mutex-backed in-memory registry. Every async fn resolves immediately;
/// safe to call from either a tokio or a non-tokio context.
pub struct InMemoryWorkflows {
    publication_coverage: PublicationCoverage,
    rows: Arc<Mutex<HashMap<(String, i32), WorkflowSpec>>>,
    /// Who wrote each row, as the Pg adapter's `created_by` column
    /// says it: [`BOOTSTRAP_AUTHOR`] for a row a bootstrap reconcile
    /// wrote, which is the discriminator that reconcile reads. A row
    /// put in by [`InMemoryWorkflows::seed`] has no entry.
    authors: Arc<Mutex<HashMap<(String, i32), String>>>,
    /// What the Pg adapter records into `event_outbox` inside the
    /// row transaction, this adapter collects here — same events at
    /// the same write points, so tests assert the event contract
    /// through the port without a database.
    recorded: Arc<Mutex<Vec<boss_core::event::Event>>>,
    /// The highest version ever discarded, per kind — the in-memory
    /// `workflow_discarded_versions`. A discarded number stays spent
    /// (backlog ce8b7d66), so `max_version` reads this beside the rows.
    discarded_high_water: Arc<Mutex<HashMap<String, i32>>>,
    /// The packets a discard counts pins in — this adapter's `jobs`
    /// table. `None` is a world with no packets, so nothing is pinned
    /// (backlog be459ab9; see [`InMemoryWorkflows::with_packets`]).
    /// The in-memory jobs store itself, not the port: the discard's
    /// count and spend happen under that store's lock, which is what
    /// orders them against an admission (backlog ce8b7d66, part 4).
    packets: Option<Arc<crate::in_memory::InMemoryJobs>>,
    /// The station registry a publish judges a spec's station references
    /// against — the double's stand-in for the `stations` table the Pg
    /// adapter reads (backlog e9bb77b3; see
    /// [`InMemoryWorkflows::with_stations`]).
    stations: Option<Arc<dyn crate::stations::StationRegistry>>,
    /// How many times each kind's `get_version` was read, failed reads
    /// included, for [`InMemoryWorkflows::version_reads`].
    version_reads: Arc<Mutex<HashMap<String, usize>>>,
    /// How many more `get_version` reads of a kind answer before every
    /// later one fails, set by [`InMemoryWorkflows::fail_version_read_after`].
    version_reads_left: Arc<Mutex<HashMap<String, usize>>>,
    /// The in-memory publication fence: held across a guarded publish,
    /// whose guard is async and so runs with `rows` unlocked (review R3
    /// of car 8715776d), so two publishes still judge and flip one at a
    /// time, as they do under the Pg adapter's table lock.
    publishing: Arc<tokio::sync::Mutex<()>>,
}

impl Default for InMemoryWorkflows {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryWorkflows {
    /// Overwrite who a row says wrote it, for a test of what reads that.
    #[cfg(test)]
    pub(crate) fn set_author(&self, kind: &str, version: i32, author: &str) {
        self.authors
            .lock()
            .unwrap()
            .insert((kind.to_string(), version), author.to_string());
    }

    /// Trusted deployment initialization only. Runtime publication uses
    /// `guarded`; no request can select this bootstrap capability.
    pub fn for_bootstrap() -> Self {
        Self {
            publication_coverage: PublicationCoverage::TrustedBootstrap,
            ..Self::new()
        }
    }

    pub fn new() -> Self {
        Self {
            rows: Arc::new(Mutex::new(HashMap::new())),
            authors: Arc::new(Mutex::new(HashMap::new())),
            recorded: Arc::new(Mutex::new(Vec::new())),
            discarded_high_water: Arc::new(Mutex::new(HashMap::new())),
            packets: None,
            stations: None,
            publication_coverage: PublicationCoverage::Unconfigured,
            version_reads: Arc::new(Mutex::new(HashMap::new())),
            version_reads_left: Arc::new(Mutex::new(HashMap::new())),
            publishing: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    /// Let the next `reads` `get_version` reads of `kind` answer, and
    /// fail every one after them with a storage error until
    /// [`InMemoryWorkflows::restore_version_read`] — the registry twin
    /// of `InMemoryJobs::fail_steps_read_after`. A step write reads its
    /// packet's pinned version more than once (the readiness pass, the
    /// declared-terminal close, the catch-all's outcome), and the two
    /// reads behind the first read a failure as "no terminal" and "no
    /// outcome" (backlog 0887d2a9), so only a counted failure reaches
    /// them.
    pub fn fail_version_read_after(&self, kind: &str, reads: usize) {
        if let Ok(mut left) = self.version_reads_left.lock() {
            left.insert(kind.to_string(), reads);
        }
    }

    /// Restore `get_version` reads of `kind` after
    /// [`InMemoryWorkflows::fail_version_read_after`].
    pub fn restore_version_read(&self, kind: &str) {
        if let Ok(mut left) = self.version_reads_left.lock() {
            left.remove(kind);
        }
    }

    /// How many times `kind`'s versions have been read through
    /// `get_version`, failed reads included — what a sweep over
    /// [`InMemoryWorkflows::fail_version_read_after`] counts its
    /// positions from.
    pub fn version_reads(&self, kind: &str) -> usize {
        self.version_reads
            .lock()
            .map(|reads| reads.get(kind).copied().unwrap_or(0))
            .unwrap_or(0)
    }

    /// Explicit unjudged fixture setup, never an operational API adapter.
    pub fn for_fixture() -> Self {
        Self {
            publication_coverage: PublicationCoverage::Fixture,
            ..Self::new()
        }
    }

    pub fn guarded(source: Arc<dyn boss_policy_client::coverage::CoverageSnapshotSource>) -> Self {
        Self {
            publication_coverage: PublicationCoverage::Runtime(source),
            ..Self::new()
        }
    }

    /// Count the packets pinned to a draft in `jobs` before discarding
    /// it, as the Pg adapter counts them in the jobs table of its own
    /// database — pass the store the test admits packets through.
    ///
    /// WHY (backlog be459ab9, found by the adapters-agree suite on its
    /// first run): the port says a draft any packet is pinned to is
    /// refused (ce8b7d66), and only Postgres kept that promise, because
    /// only Postgres could see packets. A caller reaching this adapter
    /// without the HTTP route's pre-check discarded a pinned draft.
    ///
    /// AND THE DISCARD SPENDS THE NUMBER IN THAT STORE (backlog
    /// ce8b7d66, part 4): the count and the spend happen under `jobs`'
    /// own lock, and `jobs` refuses every later admission onto the pair
    /// under that lock too — so an admission is either counted by the
    /// discard or refused by it, never pinned to a removed draft. That
    /// is why this takes the in-memory store and not the port: the
    /// ordering is a lock only the store has.
    pub fn with_packets(mut self, jobs: Arc<crate::in_memory::InMemoryJobs>) -> Self {
        self.packets = Some(jobs);
        self
    }

    /// Judge every publish's station references — a `station` audience, a
    /// step's `at`, an `owner` — against `stations`' active rows, as the Pg adapter
    /// judges them against its own `stations` table (backlog e9bb77b3).
    /// Unwired, a runtime registry refuses a spec that names a station
    /// (`StationsUnavailable`) and a fixture leaves it unjudged.
    pub fn with_stations(mut self, stations: Arc<dyn crate::stations::StationRegistry>) -> Self {
        self.stations = Some(stations);
        self
    }

    async fn station_roster(&self) -> StationRoster {
        match &self.stations {
            Some(registry) => match registry.list_active().await {
                Ok(rows) => StationRoster::Rows(rows),
                Err(e) => StationRoster::Unavailable(e.to_string()),
            },
            None if self.publication_coverage.requires_stations() => StationRoster::Unavailable(
                "no station registry is wired to this workflow registry".into(),
            ),
            None => StationRoster::Unjudged,
        }
    }

    /// The live route sets a changed contract of `kind` is judged against,
    /// read through the wired station registry (aae79d4d).
    async fn parent_routes(&self, roster: &StationRoster, kind: &str) -> ParentRoutes {
        let mut routes = ParentRoutes::new();
        if let Some(registry) = &self.stations {
            for station in roster.routes_to_read(kind) {
                let live = registry
                    .live_routing(&station)
                    .await
                    .map_err(|error| error.to_string());
                routes.insert(station, live);
            }
        }
        routes
    }

    /// Every event a write method recorded, in write order — the
    /// in-memory stand-in for `SELECT ... FROM event_outbox`.
    pub fn recorded_events(&self) -> Vec<boss_core::event::Event> {
        self.recorded.lock().unwrap().clone()
    }

    fn record(&self, event: boss_core::event::Event) {
        self.recorded.lock().unwrap().push(event);
    }

    /// Seed helper for tests + bootstrap. Inserts a row as-is without
    /// versioning logic — used for the seed migration. The seeded
    /// row is NOT marked bootstrap-owned (use `seed_bootstrap` for
    /// that semantic).
    pub fn seed(&self, spec: WorkflowSpec) -> Result<(), WorkflowError> {
        let mut rows = self.rows.lock().unwrap();
        if rows.contains_key(&(spec.kind.clone(), spec.version)) {
            return Err(WorkflowError::Conflict(format!(
                "row already exists: {}@{}",
                spec.kind, spec.version
            )));
        }
        rows.insert((spec.kind.clone(), spec.version), spec);
        Ok(())
    }

    fn snapshot(&self) -> Vec<WorkflowSpec> {
        let rows = self.rows.lock().unwrap();
        rows.values().cloned().collect()
    }
}

/// The in-memory allocator's one question, asked by every path that
/// assigns a number: the highest version `kind` has spent, over its
/// live rows and its discarded drafts. Takes the rows already locked,
/// because the reconcile holds that lock while it allocates.
/// Compare every authored field, excluding only adapter-assigned provenance.
fn authored_body_matches(spec: &WorkflowSpec, row: &WorkflowSpec) -> bool {
    *row == WorkflowSpec {
        version: row.version,
        status: row.status,
        created_at: row.created_at,
        authoring_job_id: row.authoring_job_id,
        ..spec.clone()
    }
}

fn spent_high_water(
    rows: &HashMap<(String, i32), WorkflowSpec>,
    discarded: &Mutex<HashMap<String, i32>>,
    kind: &str,
) -> Option<i32> {
    let live = rows
        .keys()
        .filter(|(k, _)| k == kind)
        .map(|(_, v)| *v)
        .max();
    let spent = discarded.lock().unwrap().get(kind).copied();
    live.max(spent)
}

#[async_trait]
impl WorkflowRegistry for InMemoryWorkflows {
    fn try_lock_active_selection_rows(
        &self,
    ) -> Result<Option<Box<dyn WorkflowSelectionRows + '_>>, crate::port::JobsError> {
        let guard = match self.rows.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err(crate::port::JobsError::Storage(
                    "workflow selection lock poisoned".into(),
                ));
            }
        };
        let mut active: Vec<_> = guard
            .values()
            .filter(|row| row.status == WorkflowStatus::Active)
            .cloned()
            .collect();
        active.sort_by(|left, right| left.kind.cmp(&right.kind));
        Ok(Some(Box::new(LockedWorkflowSelectionRows {
            _guard: guard,
            active,
        })))
    }
    fn lock_active_selection_rows(
        &self,
    ) -> Result<Box<dyn WorkflowSelectionRows + '_>, crate::port::JobsError> {
        let guard = self.rows.lock().map_err(|_| {
            crate::port::JobsError::Storage("workflow selection lock poisoned".into())
        })?;
        let mut active: Vec<_> = guard
            .values()
            .filter(|row| row.status == WorkflowStatus::Active)
            .cloned()
            .collect();
        active.sort_by(|left, right| left.kind.cmp(&right.kind));
        Ok(Box::new(LockedWorkflowSelectionRows {
            _guard: guard,
            active,
        }))
    }
    async fn publish_authored_if_absent(
        &self,
        mut spec: WorkflowSpec,
        authoring_job_id: JobId,
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
    ) -> Result<WorkflowSpec, WorkflowError> {
        let stations = self.station_roster().await;
        stations.gate_viability(&spec)?;
        // An equal durable first record is a read, not a new publication.
        // Its original provenance survives a dark external holder source.
        {
            let rows = self.rows.lock().map_err(|_| {
                WorkflowError::Storage("conditional workflow row lock is poisoned".into())
            })?;
            if let Some(active) = rows.values().find(|row| {
                row.kind == spec.kind
                    && row.status == WorkflowStatus::Active
                    && authored_body_matches(&spec, row)
            }) {
                return Ok(active.clone());
            }
        }
        let snapshot = self.publication_coverage.read().await?;
        let routes = self.parent_routes(&stations, &spec.kind).await;
        // The publication fence, as every other writer of an Active row
        // takes it — the guarded publishes, `retire` and
        // `bootstrap_reconcile`, the last two since backlog c00f305a
        // (backlog d5c59e57): a guarded publish runs its guard
        // with `rows` unlocked and refuses if the baselines moved, so an
        // Active v1 written in that window refused an ordinary publish
        // and flaked gate d71bd165. The Pg adapter's conditional insert
        // already takes the same SHARE ROW EXCLUSIVE table lock its
        // guarded publish holds across the guard.
        let _publishing = self.publishing.lock().await;
        let mut rows = self.rows.lock().map_err(|_| {
            WorkflowError::Storage("conditional workflow row lock is poisoned".into())
        })?;
        let existing: Vec<_> = rows.values().filter(|row| row.kind == spec.kind).collect();
        if let Some(active) = existing
            .iter()
            .find(|row| row.status == WorkflowStatus::Active)
            && authored_body_matches(&spec, active)
        {
            return Ok((*active).clone());
        }
        let discarded = self.discarded_high_water.lock().map_err(|_| {
            WorkflowError::Storage("conditional workflow history lock is poisoned".into())
        })?;
        if !existing.is_empty() || discarded.contains_key(&spec.kind) {
            return Err(WorkflowError::Conflict(format!(
                "conditional publication keeps existing workflow history for {}",
                spec.kind
            )));
        }
        gate_new_durable_declarations(&spec)?;
        let active = rows
            .values()
            .filter(|s| s.status == WorkflowStatus::Active)
            .cloned()
            .collect::<Vec<_>>();
        judge_publication(snapshot.as_ref(), &active, &spec)?;
        stations.gate_admission_duties(&active, &spec)?;
        // The kind has no row, so a contract it declares is its first.
        let accepted = stations.gate_return_transition(&[], &[], &spec, &routes)?;
        spec.version = 1;
        spec.status = WorkflowStatus::Active;
        spec.created_at = now;
        spec.authoring_job_id = Some(*authoring_job_id.inner().as_uuid());
        let event = record_acceptance(
            crate::events::workflow_registry_event_at(
                crate::events::WORKFLOW_PUBLISHED,
                actor,
                &spec,
                now,
            ),
            &accepted,
        );
        let mut recorded = self.recorded.lock().map_err(|_| {
            WorkflowError::Storage("conditional workflow event lock is poisoned".into())
        })?;
        self.authors
            .lock()
            .map_err(|_| WorkflowError::Storage("workflow author lock is poisoned".into()))?
            .insert((spec.kind.clone(), 1), format!("job-{authoring_job_id}"));
        rows.insert((spec.kind.clone(), 1), spec.clone());
        recorded.push(event);
        Ok(spec)
    }
    async fn get_active(&self, kind: &str) -> Result<WorkflowSpec, WorkflowError> {
        let rows = self.snapshot();
        rows.into_iter()
            .find(|r| r.kind == kind && r.status == WorkflowStatus::Active)
            .ok_or_else(|| WorkflowError::NotFound(format!("no active kind: {kind}")))
    }

    async fn get_version(&self, kind: &str, version: i32) -> Result<WorkflowSpec, WorkflowError> {
        if let Ok(mut reads) = self.version_reads.lock() {
            *reads.entry(kind.to_string()).or_default() += 1;
        }
        if let Ok(mut left) = self.version_reads_left.lock()
            && let Some(n) = left.get_mut(kind)
        {
            if *n == 0 {
                return Err(WorkflowError::Storage(format!(
                    "{kind}@v{version} unreadable (injected by fail_version_read_after)"
                )));
            }
            *n -= 1;
        }
        let rows = self.rows.lock().unwrap();
        rows.get(&(kind.to_string(), version))
            .cloned()
            .ok_or_else(|| WorkflowError::NotFound(format!("{kind}@v{version}")))
    }

    async fn list_active(
        &self,
        category: Option<&str>,
    ) -> Result<Vec<WorkflowSpec>, WorkflowError> {
        let mut rows: Vec<WorkflowSpec> = self
            .snapshot()
            .into_iter()
            .filter(|r| r.status == WorkflowStatus::Active)
            .filter(|r| category.is_none_or(|c| r.category == c))
            .collect();
        rows.sort_by(|a, b| a.kind.cmp(&b.kind));
        Ok(rows)
    }

    async fn list_versions(&self, kind: &str) -> Result<Vec<WorkflowSpec>, WorkflowError> {
        let mut rows: Vec<WorkflowSpec> = self
            .snapshot()
            .into_iter()
            .filter(|r| r.kind == kind)
            .collect();
        rows.sort_by_key(|r| r.version);
        Ok(rows)
    }

    async fn lineage_names(&self) -> Result<Vec<String>, WorkflowError> {
        let names: std::collections::BTreeSet<String> =
            self.snapshot().into_iter().map(|r| r.kind).collect();
        Ok(names.into_iter().collect())
    }

    async fn row_authors(&self) -> Result<Vec<RowAuthor>, WorkflowError> {
        let rows = self.rows.lock().unwrap();
        let authors = self.authors.lock().unwrap();
        let mut out: Vec<RowAuthor> = rows
            .keys()
            .map(|key| RowAuthor {
                kind: key.0.clone(),
                version: key.1,
                created_by: authors.get(key).cloned().unwrap_or_else(|| "seed".into()),
            })
            .collect();
        out.sort();
        Ok(out)
    }

    async fn passkey_baseline_rows(&self) -> Result<Vec<WorkflowSpec>, WorkflowError> {
        Ok(crate::publish_passkey::baselines(self.snapshot().iter()))
    }

    async fn create_draft(
        &self,
        mut spec: WorkflowSpec,
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
    ) -> Result<WorkflowSpec, WorkflowError> {
        let mut rows = self.rows.lock().unwrap();
        let next = spent_high_water(&rows, &self.discarded_high_water, &spec.kind).unwrap_or(0) + 1;
        spec.version = next;
        spec.status = WorkflowStatus::Draft;
        spec.created_at = now;
        let key = (spec.kind.clone(), spec.version);
        rows.insert(key.clone(), spec.clone());
        self.authors.lock().unwrap().insert(key, actor.to_string());
        drop(rows);
        self.record(crate::events::workflow_registry_event(
            crate::events::WORKFLOW_DRAFT_SAVED,
            actor,
            &spec,
        ));
        Ok(spec)
    }

    async fn publish_guarded(
        &self,
        kind: &str,
        guard: PublishGuard<'_>,
        actor: &boss_core::actor::ActorId,
        _now: DateTime<Utc>,
    ) -> Result<WorkflowSpec, WorkflowError> {
        let snapshot = self.publication_coverage.read().await?;
        // Read before the row lock: the roster read is async, and the
        // lock below is a std mutex held across no await.
        let stations = self.station_roster().await;
        let routes = self.parent_routes(&stations, kind).await;
        let _publishing = self.publishing.lock().await;
        let latest = |rows: &HashMap<(String, i32), WorkflowSpec>| {
            rows.values()
                .filter(|r| r.kind == kind && r.status == WorkflowStatus::Draft)
                .max_by_key(|r| r.version)
                .cloned()
        };
        let (latest_draft, judged, accepted) = {
            let rows = self.rows.lock().unwrap();

            // Find the latest draft for this kind.
            let latest_draft = latest(&rows).ok_or_else(|| {
                WorkflowError::NotFound(format!("no draft to publish for kind: {kind}"))
            })?;

            // The publish gate — refuse before any row flips.
            stations.gate(&latest_draft)?;

            let active = rows
                .values()
                .filter(|s| s.status == WorkflowStatus::Active)
                .cloned()
                .collect::<Vec<_>>();
            judge_publication(snapshot.as_ref(), &active, &latest_draft)?;
            stations.gate_admission_duties(&active, &latest_draft)?;
            let baselines = crate::publish_passkey::baselines(rows.values());
            let accepted = stations.gate_return_transition(
                &baselines,
                &went_live(rows.values(), kind),
                &latest_draft,
                &routes,
            )?;
            (latest_draft, baselines, accepted)
        };
        // The guard is async (it may read), so it runs with the row lock
        // released — and the flip below goes ahead only over exactly the
        // rows it judged (review R3 of car 8715776d).
        guard(judged.clone(), latest_draft.clone()).await?;
        let mut rows = self.rows.lock().unwrap();
        if latest(&rows).as_ref() != Some(&latest_draft)
            || crate::publish_passkey::baselines(rows.values()) != judged
        {
            return Err(WorkflowError::Conflict(format!(
                "the {kind} rows moved while its publish was judged — nothing was retired or \
                 published; publish again"
            )));
        }

        // Demote any currently-active row for this kind.
        for ((k, _), row) in rows.iter_mut() {
            if k == kind && row.status == WorkflowStatus::Active {
                row.status = WorkflowStatus::Retired;
            }
        }

        // Promote the draft.
        let key = (latest_draft.kind.clone(), latest_draft.version);
        let row = rows.get_mut(&key).unwrap();
        row.status = WorkflowStatus::Active;
        let promoted = row.clone();
        drop(rows);
        self.record(record_acceptance(
            crate::events::workflow_registry_event(
                crate::events::WORKFLOW_PUBLISHED,
                actor,
                &promoted,
            ),
            &accepted,
        ));
        Ok(promoted)
    }

    async fn retire(
        &self,
        kind: &str,
        actor: &boss_core::actor::ActorId,
        _now: DateTime<Utc>,
    ) -> Result<(), WorkflowError> {
        // The publication fence (backlog c00f305a): flipping an Active
        // row to Retired moves that kind's passkey baseline, which a
        // guarded publish compares around its unlocked guard, so a retire
        // landing in that window refused the publish as "rows moved".
        let _publishing = self.publishing.lock().await;
        let mut rows = self.rows.lock().unwrap();
        let any_active = rows
            .values()
            .any(|r| r.kind == kind && r.status == WorkflowStatus::Active);
        if !any_active {
            // Idempotent — nothing to do, so nothing to record.
            return Ok(());
        }
        let mut retired: Option<WorkflowSpec> = None;
        for ((k, _), row) in rows.iter_mut() {
            if k == kind && row.status == WorkflowStatus::Active {
                row.status = WorkflowStatus::Retired;
                retired = Some(row.clone());
            }
        }
        drop(rows);
        if let Some(spec) = retired {
            self.record(crate::events::workflow_registry_event(
                crate::events::WORKFLOW_RETIRED,
                actor,
                &spec,
            ));
        }
        Ok(())
    }

    async fn discard_draft(
        &self,
        kind: &str,
        version: i32,
        actor: &boss_core::actor::ActorId,
        _now: DateTime<Utc>,
    ) -> Result<(), WorkflowError> {
        let key = (kind.to_string(), version);
        // ONE HOLD OVER THE WHOLE DISCARD (backlog ce8b7d66, part 4):
        // the row is judged, the pins counted and the number spent, and
        // the row removed, all while these rows are held — the Pg
        // adapter's `FOR UPDATE` on the draft. The count and the spend
        // take the jobs store's lock inside it (rows, then jobs; nothing
        // takes them the other way round), which is the lock every
        // admission checks the spent pairs under. Nothing here awaits.
        let mut rows = self.rows.lock().unwrap();
        let Some(status) = rows.get(&key).map(|r| r.status) else {
            return Err(WorkflowError::NotFound(format!("{kind} v{version}")));
        };
        if status != WorkflowStatus::Draft {
            return Err(WorkflowError::Conflict(format!(
                "{kind} v{version} is {status:?}, not a draft — an active or retired \
                 version is history; only a draft (which admitted nothing) can \
                 be discarded"
            )));
        }

        // Keep the rows hold until the number is recorded as spent.
        // Dropping it first exposed an absent row with no history to
        // conditional publication and ordinary allocation (69c8aee1).
        // Every allocator takes rows then history; nothing takes the
        // history hold before rows. Acquire it before spending a pin
        // pair too, so a poisoned history lock refuses before mutation.
        let mut high = self.discarded_high_water.lock().map_err(|_| {
            WorkflowError::Storage("workflow discard history lock is poisoned".into())
        })?;

        // A pinned draft is not pre-history (backlog ce8b7d66): the
        // same count and the same sentence the Pg adapter refuses with
        // inside its discard transaction.
        if let Some(packets) = &self.packets {
            let pinned = packets.spend_workflow_version_unless_pinned(kind, version);
            if pinned.count > 0 {
                return Err(WorkflowError::Conflict(
                    pinned.discard_refusal(kind, version),
                ));
            }
        }

        let removed = rows.remove(&key);
        let Some(spec) = removed else {
            // Unreachable under the hold above; refused rather than
            // recorded, as the Pg adapter's `rows_affected() != 1` is.
            return Err(WorkflowError::Conflict(format!(
                "{kind} v{version} was not a draft when the discard reached it"
            )));
        };
        // The number stays spent: the next allocation reads above it.
        let entry = high.entry(kind.to_string()).or_insert(version);
        *entry = (*entry).max(version);
        drop(high);
        drop(rows);
        self.record(crate::events::workflow_registry_event(
            crate::events::WORKFLOW_DRAFT_DISCARDED,
            actor,
            &spec,
        ));
        Ok(())
    }

    async fn reject_draft(
        &self,
        kind: &str,
        version: i32,
        actor: &boss_core::actor::ActorId,
        _now: DateTime<Utc>,
    ) -> Result<(), WorkflowError> {
        // One hold over judge, count and flip, as the discard takes it
        // (rows, then jobs). Nothing here awaits.
        let mut rows = self
            .rows
            .lock()
            .map_err(|_| WorkflowError::Storage("workflow row lock is poisoned".into()))?;
        let key = (kind.to_string(), version);
        let Some(status) = rows.get(&key).map(|r| r.status) else {
            return Err(WorkflowError::NotFound(format!("{kind} v{version}")));
        };
        match status {
            WorkflowStatus::Rejected => return Ok(()),
            WorkflowStatus::Draft => {}
            other => {
                return Err(WorkflowError::Conflict(
                    crate::port::PinnedJobs::reject_history(kind, version, other.as_str()),
                ));
            }
        }
        // No packets handed to this adapter is a world where nothing is
        // pinned (`with_packets`), so every reject there refuses.
        let pinned = match &self.packets {
            Some(p) => {
                p.workflow_version_pins(kind, version)
                    .ok_or_else(|| {
                        WorkflowError::Storage("the jobs store lock is poisoned".into())
                    })?
                    .count
            }
            None => 0,
        };
        if pinned == 0 {
            return Err(WorkflowError::Conflict(
                crate::port::PinnedJobs::reject_needs_traffic(kind, version),
            ));
        }
        let Some(row) = rows.get_mut(&key) else {
            return Err(WorkflowError::NotFound(format!("{kind} v{version}")));
        };
        row.status = WorkflowStatus::Rejected;
        let rejected = row.clone();
        drop(rows);
        self.record(crate::events::workflow_registry_event(
            crate::events::WORKFLOW_DRAFT_REJECTED,
            actor,
            &rejected,
        ));
        Ok(())
    }

    async fn publish_authored_guarded(
        &self,
        mut spec: WorkflowSpec,
        authoring_job_id: JobId,
        guard: PublishGuard<'_>,
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
    ) -> Result<WorkflowSpec, WorkflowError> {
        let snapshot = self.publication_coverage.read().await?;
        // Same gate as `publish` — this path writes an active row
        // with no draft ever existing, so it needs its own check.
        let stations = self.station_roster().await;
        stations.gate(&spec)?;
        let routes = self.parent_routes(&stations, &spec.kind).await;

        let _publishing = self.publishing.lock().await;
        let (judged, accepted) = {
            let rows = self.rows.lock().unwrap();
            let active = rows
                .values()
                .filter(|s| s.status == WorkflowStatus::Active)
                .cloned()
                .collect::<Vec<_>>();
            judge_publication(snapshot.as_ref(), &active, &spec)?;
            stations.gate_admission_duties(&active, &spec)?;
            let baselines = crate::publish_passkey::baselines(rows.values());
            let accepted = stations.gate_return_transition(
                &baselines,
                &went_live(rows.values(), &spec.kind),
                &spec,
                &routes,
            )?;
            (baselines, accepted)
        };
        // As `publish_guarded`: the async guard runs unlocked, and the
        // write goes ahead only over the rows it judged.
        guard(judged.clone(), spec.clone()).await?;
        let mut rows = self.rows.lock().unwrap();
        if crate::publish_passkey::baselines(rows.values()) != judged {
            return Err(WorkflowError::Conflict(format!(
                "the {} rows moved while its publish was judged — nothing was published; \
                 publish again",
                spec.kind
            )));
        }
        let next = spent_high_water(&rows, &self.discarded_high_water, &spec.kind).unwrap_or(0) + 1;
        spec.version = next;
        spec.status = WorkflowStatus::Active;
        spec.created_at = now;
        spec.authoring_job_id = Some(*authoring_job_id.inner().as_uuid());

        let key = (spec.kind.clone(), spec.version);
        // Retire any currently-active row of the same kind.
        for ((k, _), row) in rows.iter_mut() {
            if k == &spec.kind && row.status == WorkflowStatus::Active {
                row.status = WorkflowStatus::Retired;
            }
        }
        // The new row was published via a Job — operator-owned, NOT
        // bootstrap. Its author says so, as the Pg adapter writes it,
        // so future reconciles preserve it. Written before the row lock
        // goes, as that adapter's one INSERT does: an export that saw
        // the row first would name the wrong author for it.
        self.authors
            .lock()
            .unwrap()
            .insert(key.clone(), format!("job-{authoring_job_id}"));
        rows.insert(key, spec.clone());
        drop(rows);

        self.record(record_acceptance(
            crate::events::workflow_registry_event(crate::events::WORKFLOW_PUBLISHED, actor, &spec),
            &accepted,
        ));
        Ok(spec)
    }

    async fn bootstrap_reconcile(
        &self,
        defaults: &[WorkflowSpec],
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
    ) -> Result<KindReconcileStats, WorkflowError> {
        let mut stats = KindReconcileStats::default();
        // Inserted/republished rows record `jobs.kind.published`;
        // preserved/unchanged rows touched nothing and record
        // nothing. Collected here and pushed after the row locks
        // drop.
        let mut events: Vec<boss_core::event::Event> = Vec::new();
        let step_types = crate::step_registry::StepRegistry::v1();
        // The publication fence, as `retire` takes it (backlog c00f305a):
        // an inserted or republished Active row moves the passkey
        // baselines a guarded publish compares around its unlocked guard.
        let stations = self.station_roster().await;
        let _publishing = self.publishing.lock().await;
        let mut rows = self.rows.lock().unwrap();
        let mut authors = self.authors.lock().unwrap();

        for default in defaults {
            // Platform seeding sets rows ACTIVE, so it answers to the
            // publish gate too. An unviable default is refused here
            // rather than seeded and quarantined at the next boot.
            if let Err(problems) = crate::workflow_lint::gate_active_with(default, &step_types) {
                tracing::error!(
                    kind = %default.kind,
                    problems = %problems.iter().map(|p| p.to_string()).collect::<Vec<_>>().join("; "),
                    "platform Workflow default fails the viability lint — refusing to seed it"
                );
                stats.rejected += 1;
                continue;
            }
            let active = rows
                .values()
                .filter(|s| s.status == WorkflowStatus::Active)
                .cloned()
                .collect::<Vec<_>>();
            match stations.gate_admission_duties(&active, default) {
                Err(WorkflowError::Conflict(why)) => {
                    refuse_default_for_duties(default, &why);
                    stats.rejected += 1;
                    continue;
                }
                judged => judged?,
            }
            // Find the active row for this kind, if any.
            let active_key: Option<(String, i32)> = rows
                .iter()
                .find(|((k, _), r)| k == &default.kind && r.status == WorkflowStatus::Active)
                .map(|((k, v), _)| (k.clone(), *v));

            match active_key {
                None => {
                    // No active row — insert as v1, active,
                    // bootstrap-owned. Force version=1 + status=Active
                    // even if the default carried different values, so
                    // a malformed default can't sneak a draft into the
                    // active slot.
                    let mut spec = default.clone();
                    // 1 on a kind that never had a row; above every
                    // spent number otherwise, so a discarded draft's
                    // number is never reused (backlog ce8b7d66).
                    spec.version = spent_high_water(&rows, &self.discarded_high_water, &spec.kind)
                        .unwrap_or(0)
                        + 1;
                    spec.status = WorkflowStatus::Active;
                    // The reconcile's own instant, as the Pg adapter
                    // binds it — not the default's, which is whenever
                    // the seed was built in memory (backlog be459ab9).
                    spec.created_at = now;
                    let key = (spec.kind.clone(), spec.version);
                    rows.insert(key.clone(), spec.clone());
                    authors.insert(key, BOOTSTRAP_AUTHOR.into());
                    events.push(crate::events::workflow_registry_event(
                        crate::events::WORKFLOW_PUBLISHED,
                        actor,
                        &spec,
                    ));
                    stats.inserted += 1;
                }
                Some(key) => {
                    let existing = rows.get(&key).expect("just located it").clone();
                    if authors.get(&key).is_some_and(|a| a == BOOTSTRAP_AUTHOR) {
                        if !kind_body_matches(&existing, default) {
                            // Publish a NEW version and retire the old
                            // one. This used to rewrite the body in
                            // place and keep the version, on the theory
                            // that a fixup should not look like a
                            // publish — but a Job pins the version it
                            // opened under, so an in-place rewrite
                            // silently re-points every in-flight Job at
                            // a spec it never agreed to. Two feedback
                            // Jobs were stranded exactly that way: their
                            // steps stayed the old shape while closure
                            // came to depend on branch steps they never
                            // had.
                            let next =
                                spent_high_water(&rows, &self.discarded_high_water, &default.kind)
                                    .unwrap_or(0)
                                    + 1;
                            let mut retired = existing.clone();
                            retired.status = WorkflowStatus::Retired;
                            rows.insert(key.clone(), retired);

                            let mut published = default.clone();
                            published.version = next;
                            published.status = WorkflowStatus::Active;
                            // As the Pg adapter writes it: this instant,
                            // and no authoring packet (backlog be459ab9).
                            published.created_at = now;
                            published.authoring_job_id = None;
                            let new_key = (published.kind.clone(), next);
                            rows.insert(new_key.clone(), published.clone());
                            authors.insert(new_key, BOOTSTRAP_AUTHOR.into());
                            events.push(crate::events::workflow_registry_event(
                                crate::events::WORKFLOW_PUBLISHED,
                                actor,
                                &published,
                            ));
                            stats.republished += 1;
                        } else {
                            stats.unchanged += 1;
                        }
                    } else {
                        // Operator-owned — preserve untouched.
                        stats.preserved += 1;
                    }
                }
            }
        }
        drop(rows);
        drop(authors);
        for event in events {
            self.record(event);
        }

        Ok(stats)
    }
}

// ---------------------------------------------------------------------------
// Postgres adapter
// ---------------------------------------------------------------------------

#[cfg(feature = "postgres")]
mod pg {
    use super::*;
    use sqlx::PgPool;

    pub struct PgWorkflows {
        pool: PgPool,
        publication_coverage: PublicationCoverage,
    }

    pub(crate) async fn active_workflow_in<'e>(
        exec: impl sqlx::PgExecutor<'e>,
        kind: &str,
        lock: bool,
    ) -> Result<Option<WorkflowSpec>, WorkflowError> {
        let suffix = if lock { " FOR SHARE" } else { "" };
        let row: Option<Row> = sqlx::query_as(&format!(
            "SELECT kind, version, status, label, description, category,
                    subject_kinds, steps, metadata_schema, entitlements, metadata,
                    on_complete_create, owning_team, authoring_job_id, created_at
             FROM workflows WHERE kind = $1 AND status = 'active'{suffix}",
        ))
        .bind(kind)
        .fetch_optional(exec)
        .await
        .map_err(|error| WorkflowError::Storage(error.to_string()))?;
        row.map(row_to_spec).transpose()
    }

    /// Every version of `kind` that went live, the live one among them:
    /// what [`crate::station_returns::ReturnContract::withdrawn_field`]
    /// judges a contract against. A draft is not one of them.
    pub(crate) async fn went_live_in(
        conn: &mut sqlx::PgConnection,
        kind: &str,
    ) -> Result<Vec<WorkflowSpec>, WorkflowError> {
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT kind, version, status, label, description, category,
                    subject_kinds, steps, metadata_schema, entitlements, metadata,
                    on_complete_create, owning_team, authoring_job_id, created_at
             FROM workflows WHERE kind = $1 AND status IN ('active', 'retired')",
        )
        .bind(kind)
        .fetch_all(conn)
        .await
        .map_err(|error| WorkflowError::Storage(error.to_string()))?;
        rows.into_iter().map(row_to_spec).collect()
    }

    /// The exact version a packet or frame is pinned to, whatever its
    /// status now: a station frame returns on the protocol it was admitted
    /// on, not on today's active row (ac03ddee D9).
    pub(crate) async fn workflow_version_in<'e>(
        exec: impl sqlx::PgExecutor<'e>,
        kind: &str,
        version: i32,
    ) -> Result<Option<WorkflowSpec>, WorkflowError> {
        let row: Option<Row> = sqlx::query_as(
            "SELECT kind, version, status, label, description, category,
                    subject_kinds, steps, metadata_schema, entitlements, metadata,
                    on_complete_create, owning_team, authoring_job_id, created_at
             FROM workflows WHERE kind = $1 AND version = $2 FOR SHARE",
        )
        .bind(kind)
        .bind(version)
        .fetch_optional(exec)
        .await
        .map_err(|error| WorkflowError::Storage(error.to_string()))?;
        row.map(row_to_spec).transpose()
    }

    pub(crate) async fn active_rows_in<'e, E>(
        exec: E,
        category: Option<&str>,
    ) -> Result<Vec<WorkflowSpec>, WorkflowError>
    where
        E: sqlx::Executor<'e, Database = sqlx::Postgres>,
    {
        // BYTE order, `COLLATE "C"`: a bare `ORDER BY kind` sorts by
        // the database's locale, which ignores `-` at first level,
        // so `ab` came before `a-z` here and after it in memory —
        // the order a listing answered depended on the server it
        // ran against (backlog be459ab9, found by the adapters-agree
        // suite on its first run).
        let rows: Vec<Row> = match category {
            Some(c) => {
                sqlx::query_as(
                    "SELECT kind, version, status, label, description, category,
                            subject_kinds, steps, metadata_schema, entitlements, metadata,
                            on_complete_create, owning_team, authoring_job_id, created_at
                     FROM workflows
                     WHERE status = 'active' AND category = $1
                     ORDER BY kind COLLATE \"C\"",
                )
                .bind(c)
                .fetch_all(exec)
                .await
            }
            None => {
                sqlx::query_as(
                    "SELECT kind, version, status, label, description, category,
                            subject_kinds, steps, metadata_schema, entitlements, metadata,
                            on_complete_create, owning_team, authoring_job_id, created_at
                     FROM workflows
                     WHERE status = 'active'
                     ORDER BY kind COLLATE \"C\"",
                )
                .fetch_all(exec)
                .await
            }
        }
        .map_err(|e| WorkflowError::Storage(e.to_string()))?;
        rows.into_iter().map(row_to_spec).collect()
    }

    impl PgWorkflows {
        pub fn new(pool: PgPool) -> Self {
            Self {
                pool,
                publication_coverage: PublicationCoverage::Unconfigured,
            }
        }
    }
    impl PgWorkflows {
        /// Trusted deployment initialization only. The platform seed
        /// consumes its validated local bundle with existing insert-only
        /// semantics without depending on policy or people availability.
        pub fn for_bootstrap(pool: PgPool) -> Self {
            Self {
                pool,
                publication_coverage: PublicationCoverage::TrustedBootstrap,
            }
        }

        /// Explicit unjudged fixture setup. Runtime always uses `guarded`.
        pub fn for_fixture(pool: PgPool) -> Self {
            Self {
                pool,
                publication_coverage: PublicationCoverage::Fixture,
            }
        }
        pub fn guarded(
            pool: PgPool,
            source: Arc<dyn boss_policy_client::coverage::CoverageSnapshotSource>,
        ) -> Self {
            Self {
                pool,
                publication_coverage: PublicationCoverage::Runtime(source),
            }
        }

        /// The roster `spec`'s station references are judged against: the
        /// active rows of the `stations` table in this registry's own
        /// database, read through `exec` (backlog e9bb77b3). A return
        /// declaration also needs this read to name its admitting parent
        /// if the proposed contract version changes.
        async fn station_roster<'e, E>(&self, exec: E, spec: &WorkflowSpec) -> StationRoster
        where
            E: sqlx::Executor<'e, Database = sqlx::Postgres>,
        {
            if !self.reads_stations_for(spec) {
                return StationRoster::Unjudged;
            }
            match crate::stations::active_station_rows_in(exec).await {
                Ok(rows) => StationRoster::Rows(rows),
                Err(e) => StationRoster::Unavailable(e.to_string()),
            }
        }

        fn reads_stations_for(&self, spec: &WorkflowSpec) -> bool {
            self.publication_coverage.requires_stations()
                && (crate::workflow_lint::names_a_station(spec)
                    || spec.metadata.get("returns").is_some())
        }

        /// [`Self::station_roster`] for a publication: read once no
        /// station write is in flight, and true until the publication
        /// commits. Both doors read it unlocked, so a station committing
        /// while they waited was missed, and its parent was neither asked
        /// to accept a raised contract nor recorded (backlog 57be6bf1).
        async fn held_station_roster(
            &self,
            tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
            spec: &WorkflowSpec,
        ) -> StationRoster {
            if !self.reads_stations_for(spec) {
                return StationRoster::Unjudged;
            }
            hold_the_stations_in(tx).await
        }
    }

    /// Hold the station rows still until `tx` ends, and read them. SHARE
    /// waits for every station write in flight and holds off the next.
    ///
    /// THE ORDER is `workflows` and then `stations`, the one the native
    /// claim keeps: a caller holds [`publication_fence`] and has not yet
    /// written an active `workflows` row. A station publication holds
    /// `stations` and then asks FOR SHARE on active `workflows` rows
    /// (`stations::judge_admission_in`), which the fence admits, so it
    /// always ends and so does this wait.
    async fn hold_the_stations_in(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) -> StationRoster {
        let held = sqlx::query("LOCK TABLE stations IN SHARE MODE")
            .execute(&mut **tx)
            .await;
        if let Err(e) = held {
            return StationRoster::Unavailable(e.to_string());
        }
        match crate::stations::active_station_rows_in(&mut **tx).await {
            Ok(rows) => StationRoster::Rows(rows),
            Err(e) => StationRoster::Unavailable(e.to_string()),
        }
    }

    impl PgWorkflows {
        /// [`StationRoster::gate_admission_duties`] over the rows this
        /// publication's transaction reads under its fence. A fixture is
        /// unjudged; the trusted seed is not, because it inserts a missing
        /// default beside live protocols its own bundle does not describe.
        /// This gate reads the roster only when the duties bind something,
        /// so it costs no read and no lock while the default is not live;
        /// when they do, SHARE on `stations` holds station writes off
        /// until this publication commits, so a station cannot go live on
        /// the protocols this one replaces.
        async fn gate_admission_duties_in(
            &self,
            tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
            active: &[WorkflowSpec],
            candidate: &WorkflowSpec,
        ) -> Result<(), WorkflowError> {
            if matches!(self.publication_coverage, PublicationCoverage::Fixture)
                || !admission_duties_apply(active, candidate)
            {
                return Ok(());
            }
            hold_the_stations_in(tx)
                .await
                .gate_admission_duties(active, candidate)
        }

        /// The same gate for one reconciled default: false, and logged,
        /// when it refuses. It takes the fence the publish doors take.
        async fn default_keeps_duties_in(
            &self,
            tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
            default: &WorkflowSpec,
        ) -> Result<bool, WorkflowError> {
            publication_fence(tx).await?;
            let active = active_in_tx(tx).await?;
            match self.gate_admission_duties_in(tx, &active, default).await {
                Ok(()) => Ok(true),
                Err(WorkflowError::Conflict(why)) => {
                    refuse_default_for_duties(default, &why);
                    Ok(false)
                }
                Err(other) => Err(other),
            }
        }
    }

    /// The live route sets `spec`'s changed contract is judged against,
    /// read in the publication's transaction under its fence, when `spec`
    /// raises its return contract's version over `baselines` (aae79d4d) or
    /// declares its first (a1c64196);
    /// no other publication reads one, so a failed read cannot abort its
    /// transaction. A route set goes live only behind the same fence
    /// (`PgStations::publish_routing`), so a contract change and a route
    /// set judged against each other's old versions cannot both commit.
    async fn parent_routes_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        stations: &StationRoster,
        baselines: &[WorkflowSpec],
        spec: &WorkflowSpec,
    ) -> ParentRoutes {
        let mut routes = ParentRoutes::new();
        if !raises_return_contract(baselines, spec) {
            return routes;
        }
        for station in stations.routes_to_read(&spec.kind) {
            let live = crate::stations::live_routing_in(tx, &station)
                .await
                .map_err(|error| error.to_string());
            routes.insert(station, live);
        }
        routes
    }

    /// Whether publishing `candidate` over `baselines` raises its return
    /// contract's version, or gives it its first contract: the transitions
    /// that need its parent's acceptance
    /// (`StationRoster::gate_return_transition`).
    fn raises_return_contract(baselines: &[WorkflowSpec], candidate: &WorkflowSpec) -> bool {
        use crate::station_returns::ReturnContract;

        let Ok(Some(next)) = ReturnContract::read(candidate) else {
            return false;
        };
        let baseline = baselines.iter().find(|row| row.kind == candidate.kind);
        match baseline.map(ReturnContract::read) {
            None | Some(Ok(None)) => true,
            Some(Ok(Some(previous))) => next.version > previous.version,
            Some(Err(_)) => false,
        }
    }

    /// A RAISED CONTRACT KEEPS WHAT ITS STATIONS GUARANTEED BEFORE THEY
    /// NAMED THIS PROTOCOL (backlog c3a106b8). `gate_return_transition`
    /// reads the history of one protocol; a parent routes by the outcome's
    /// name, whichever protocol its child returned it on. Only a parent
    /// with live routes has made any row on it.
    async fn keeps_earlier_guarantees_in(
        conn: &mut sqlx::PgConnection,
        stations: &StationRoster,
        baselines: &[WorkflowSpec],
        candidate: &WorkflowSpec,
    ) -> Result<(), WorkflowError> {
        use crate::stations::{StationError, live_routing_in, lost_since_an_earlier_protocol};

        if !raises_return_contract(baselines, candidate) {
            return Ok(());
        }
        let Some(next) = crate::station_returns::ReturnContract::read(candidate)
            .map_err(WorkflowError::Invalid)?
        else {
            return Ok(());
        };
        let failed = |error: StationError| WorkflowError::Storage(error.to_string());
        let kind = &candidate.kind;
        for station in stations.admitting_rows(kind) {
            let Some(parent) = station.parent.as_deref() else {
                continue;
            };
            let routed = live_routing_in(&mut *conn, parent).await.map_err(failed)?;
            if routed.is_none() {
                continue;
            }
            let lost = lost_since_an_earlier_protocol(&mut *conn, station, parent, kind, &next)
                .await
                .map_err(failed)?;
            if let Some(lost) = lost {
                return Err(WorkflowError::Conflict(format!(
                    "{kind} return contract v{} cannot go live: {lost}",
                    next.version
                )));
            }
        }
        Ok(())
    }

    async fn publication_fence(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<(), WorkflowError> {
        sqlx::query(
            "LOCK TABLE workflows, workflow_discarded_versions IN SHARE ROW EXCLUSIVE MODE",
        )
        .execute(&mut **tx)
        .await
        .map_err(|e| WorkflowError::Storage(e.to_string()))?;
        Ok(())
    }

    async fn active_in_tx(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<Vec<WorkflowSpec>, WorkflowError> {
        let rows: Vec<Row> = sqlx::query_as("SELECT kind, version, status, label, description, category, subject_kinds, steps, metadata_schema, entitlements, metadata, on_complete_create, owning_team, authoring_job_id, created_at FROM workflows WHERE status = 'active' ORDER BY kind COLLATE \"C\"")
            .fetch_all(&mut **tx).await.map_err(|e| WorkflowError::Storage(e.to_string()))?;
        rows.into_iter().map(row_to_spec).collect()
    }

    /// THE PASSKEY-EDGES FENCE (review R3 of car 8715776d): one
    /// transaction-scoped advisory lock, taken by every write that can
    /// change whether a kind is passkey-protected — a guarded workflow
    /// publish, before its guard reads the dispatcher's rule graph, and
    /// each HTTP dispatcher rule publish or retire, before it judges the
    /// edges it would remove. The two registries live in one database,
    /// so holding it means no rule write commits between a publish's
    /// graph read and its flip, and no publish commits between a rule
    /// write's baseline read and its own. One function, so the key
    /// cannot drift between the two crates that take it.
    pub async fn passkey_edges_fence(conn: &mut sqlx::PgConnection) -> Result<(), WorkflowError> {
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtext('dispatcher_rules: the passkey edges'))",
        )
        .execute(conn)
        .await
        .map_err(|e| WorkflowError::Storage(e.to_string()))?;
        Ok(())
    }

    /// Every kind's passkey BASELINE ([`crate::publish_passkey::baselines`]):
    /// its active row, or, with none active, the row it last published —
    /// read in the publish's own transaction, under its fence. Public so
    /// the dispatcher's rule doors judge an edge against the same rows
    /// the publish judge reads (review R1 of car 8715776d), with this
    /// crate still the one reader of the `workflows` schema.
    pub async fn passkey_baselines(
        conn: &mut sqlx::PgConnection,
    ) -> Result<Vec<WorkflowSpec>, WorkflowError> {
        let rows: Vec<Row> = sqlx::query_as("SELECT DISTINCT ON (kind) kind, version, status, label, description, category, subject_kinds, steps, metadata_schema, entitlements, metadata, on_complete_create, owning_team, authoring_job_id, created_at FROM workflows WHERE status IN ('active', 'retired') ORDER BY kind, (status = 'active') DESC, version DESC")
            .fetch_all(conn).await.map_err(|e| WorkflowError::Storage(e.to_string()))?;
        rows.into_iter().map(row_to_spec).collect()
    }

    /// The next version of `kind`: one above every number it has
    /// SPENT — its live rows and its discarded drafts
    /// (`workflow_discarded_versions`). Every allocation path asks
    /// this, inside its own transaction, so a discarded draft's number
    /// is never handed out again and a packet pinned to it can never
    /// be re-pointed at a different protocol (backlog ce8b7d66).
    /// `GREATEST` skips NULLs, so a kind with no history gets 1.
    async fn next_version(conn: &mut sqlx::PgConnection, kind: &str) -> Result<i32, WorkflowError> {
        sqlx::query_scalar(
            "SELECT GREATEST(
                    (SELECT MAX(version) FROM workflows WHERE kind = $1),
                    (SELECT MAX(version) FROM workflow_discarded_versions WHERE kind = $1),
                    0) + 1",
        )
        .bind(kind)
        .fetch_one(conn)
        .await
        .map_err(|e| WorkflowError::Storage(e.to_string()))
    }

    async fn insert_authored(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        spec: &WorkflowSpec,
        authoring_job_id: JobId,
        event: &boss_core::event::Event,
    ) -> Result<(), WorkflowError> {
        let subject_kinds = serde_json::to_value(&spec.subject_kinds)
            .map_err(|e| WorkflowError::Invalid(e.to_string()))?;
        let steps =
            serde_json::to_value(&spec.steps).map_err(|e| WorkflowError::Invalid(e.to_string()))?;
        let triggers = serde_json::to_value(&spec.on_complete_create)
            .map_err(|e| WorkflowError::Invalid(e.to_string()))?;
        sqlx::query(
            "INSERT INTO workflows
                (kind, version, status, label, description, category,
                 subject_kinds, steps, metadata_schema, entitlements, metadata,
                 on_complete_create, owning_team, authoring_job_id,
                 created_by, created_at)
             VALUES ($1, $2, 'active', $3, $4, $5, $6, $7, $8, $9, $10, $11,
                     $12, $13, $14, $15)",
        )
        .bind(&spec.kind)
        .bind(spec.version)
        .bind(&spec.label)
        .bind(&spec.description)
        .bind(&spec.category)
        .bind(subject_kinds)
        .bind(steps)
        .bind(&spec.metadata_schema)
        .bind(&spec.entitlements)
        .bind(&spec.metadata)
        .bind(triggers)
        .bind(&spec.owning_team)
        .bind(spec.authoring_job_id)
        .bind(format!("job-{authoring_job_id}"))
        .bind(spec.created_at)
        .execute(&mut **tx)
        .await
        .map_err(|e| WorkflowError::Storage(e.to_string()))?;
        boss_events::outbox::record_event_in_tx(tx, event)
            .await
            .map_err(WorkflowError::Storage)
    }

    #[derive(sqlx::FromRow)]
    struct Row {
        kind: String,
        version: i32,
        status: String,
        label: String,
        description: Option<String>,
        category: String,
        subject_kinds: serde_json::Value,
        steps: sqlx::types::Json<Box<serde_json::value::RawValue>>,
        metadata_schema: serde_json::Value,
        entitlements: serde_json::Value,
        metadata: serde_json::Value,
        on_complete_create: serde_json::Value,
        owning_team: String,
        authoring_job_id: Option<Uuid>,
        created_at: DateTime<Utc>,
    }

    fn row_to_spec(r: Row) -> Result<WorkflowSpec, WorkflowError> {
        let subject_kinds: Vec<String> = serde_json::from_value(r.subject_kinds)
            .map_err(|e| WorkflowError::Storage(format!("subject_kinds decode: {e}")))?;
        let steps = crate::resource_history::steps(r.steps.0.get())
            .map_err(|e| WorkflowError::Storage(format!("steps decode: {e}")))?;
        let on_complete_create: Vec<JobTrigger> = serde_json::from_value(r.on_complete_create)
            .map_err(|e| WorkflowError::Storage(format!("on_complete_create decode: {e}")))?;
        let status = r
            .status
            .parse::<WorkflowStatus>()
            .map_err(WorkflowError::Storage)?;
        Ok(WorkflowSpec {
            kind: r.kind,
            version: r.version,
            status,
            label: r.label,
            description: r.description,
            category: r.category,
            subject_kinds,
            steps,
            metadata_schema: r.metadata_schema,
            entitlements: r.entitlements,
            metadata: r.metadata,
            on_complete_create,
            owning_team: r.owning_team,
            authoring_job_id: r.authoring_job_id,
            created_at: r.created_at,
        })
    }

    #[async_trait]
    impl WorkflowRegistry for PgWorkflows {
        async fn publish_authored_if_absent(
            &self,
            mut spec: WorkflowSpec,
            authoring_job_id: JobId,
            actor: &boss_core::actor::ActorId,
            now: DateTime<Utc>,
        ) -> Result<WorkflowSpec, WorkflowError> {
            self.station_roster(&self.pool, &spec)
                .await
                .gate_viability(&spec)?;
            // An equal durable first record is a read, not a new publication.
            // Its original provenance survives a dark external holder source.
            let mut replay = self
                .pool
                .begin()
                .await
                .map_err(|e| WorkflowError::Storage(e.to_string()))?;
            let active: Option<Row> = sqlx::query_as(
                "SELECT kind, version, status, label, description, category,
                    subject_kinds, steps, metadata_schema, entitlements, metadata,
                    on_complete_create, owning_team, authoring_job_id, created_at
             FROM workflows WHERE kind = $1 AND status = 'active' FOR SHARE",
            )
            .bind(&spec.kind)
            .fetch_optional(&mut *replay)
            .await
            .map_err(|e| WorkflowError::Storage(e.to_string()))?;
            let active = active.map(row_to_spec).transpose()?;
            let equal = active.filter(|row| authored_body_matches(&spec, row));
            replay
                .commit()
                .await
                .map_err(|e| WorkflowError::Storage(e.to_string()))?;
            if let Some(active) = equal {
                return Ok(active);
            }
            let snapshot = self.publication_coverage.read().await?;
            let mut tx = self
                .pool
                .begin()
                .await
                .map_err(|e| WorkflowError::Storage(e.to_string()))?;
            // An absent row cannot be locked. This short control-plane lock
            // conflicts with every ordinary workflow writer's RowExclusive
            // lock, including bootstrap and discard, without relying on
            // their cooperation with a new advisory lock. Discard acquires
            // this same table fence first to keep table/row lock order equal.
            sqlx::query(
                "LOCK TABLE workflows, workflow_discarded_versions IN SHARE ROW EXCLUSIVE MODE",
            )
            .execute(&mut *tx)
            .await
            .map_err(|e| WorkflowError::Storage(e.to_string()))?;
            let rows: Vec<Row> = sqlx::query_as(
                "SELECT kind, version, status, label, description, category,
                        subject_kinds, steps, metadata_schema, entitlements, metadata,
                        on_complete_create, owning_team, authoring_job_id, created_at
                 FROM workflows WHERE kind = $1 ORDER BY version",
            )
            .bind(&spec.kind)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| WorkflowError::Storage(e.to_string()))?;
            let rows = rows
                .into_iter()
                .map(row_to_spec)
                .collect::<Result<Vec<_>, _>>()?;
            if let Some(active) = rows.iter().find(|row| row.status == WorkflowStatus::Active)
                && authored_body_matches(&spec, active)
            {
                let active = active.clone();
                tx.commit()
                    .await
                    .map_err(|e| WorkflowError::Storage(e.to_string()))?;
                return Ok(active);
            }
            if !rows.is_empty() || next_version(&mut tx, &spec.kind).await? != 1 {
                return Err(WorkflowError::Conflict(format!(
                    "conditional publication keeps existing workflow history for {}",
                    spec.kind
                )));
            }
            gate_new_durable_declarations(&spec)?;
            let active = active_in_tx(&mut tx).await?;
            judge_publication(snapshot.as_ref(), &active, &spec)?;
            self.gate_admission_duties_in(&mut tx, &active, &spec)
                .await?;
            // The kind has no row, so a contract it declares is its first,
            // judged as the other two doors judge one: by the stations and
            // routes this transaction holds still (backlog a1c64196).
            let stations = self.held_station_roster(&mut tx, &spec).await;
            let routes = parent_routes_in(&mut tx, &stations, &[], &spec).await;
            let accepted = stations.gate_return_transition(&[], &[], &spec, &routes)?;
            spec.version = 1;
            spec.status = WorkflowStatus::Active;
            // PostgreSQL stores microseconds. The fact payload must carry
            // the exact durable row; the event time remains the supplied clock.
            spec.created_at = chrono::SubsecRound::trunc_subsecs(now, 6);
            spec.authoring_job_id = Some(*authoring_job_id.inner().as_uuid());
            let event = record_acceptance(
                crate::events::workflow_registry_event_at(
                    crate::events::WORKFLOW_PUBLISHED,
                    actor,
                    &spec,
                    now,
                ),
                &accepted,
            );
            insert_authored(&mut tx, &spec, authoring_job_id, &event).await?;
            tx.commit()
                .await
                .map_err(|e| WorkflowError::Storage(e.to_string()))?;
            Ok(spec)
        }

        async fn get_active(&self, kind: &str) -> Result<WorkflowSpec, WorkflowError> {
            active_workflow_in(&self.pool, kind, false)
                .await?
                .ok_or_else(|| WorkflowError::NotFound(format!("no active kind: {kind}")))
        }

        async fn get_version(
            &self,
            kind: &str,
            version: i32,
        ) -> Result<WorkflowSpec, WorkflowError> {
            let row: Option<Row> = sqlx::query_as(
                "SELECT kind, version, status, label, description, category,
                        subject_kinds, steps, metadata_schema, entitlements, metadata,
                        on_complete_create, owning_team, authoring_job_id, created_at
                 FROM workflows
                 WHERE kind = $1 AND version = $2",
            )
            .bind(kind)
            .bind(version)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| WorkflowError::Storage(e.to_string()))?;
            row.map(row_to_spec)
                .transpose()?
                .ok_or_else(|| WorkflowError::NotFound(format!("{kind}@v{version}")))
        }

        async fn get_versions(
            &self,
            pins: &std::collections::BTreeSet<(String, i32)>,
        ) -> Result<Vec<WorkflowSpec>, WorkflowError> {
            let (kinds, versions): (Vec<String>, Vec<i32>) = pins.iter().cloned().unzip();
            let rows: Vec<Row> = sqlx::query_as(
                "SELECT kind, version, status, label, description, category,
                        subject_kinds, steps, metadata_schema, entitlements, metadata,
                        on_complete_create, owning_team, authoring_job_id, created_at
                 FROM workflows
                 WHERE (kind, version) IN (SELECT * FROM UNNEST($1::text[], $2::int4[]))
                 ORDER BY kind COLLATE \"C\", version",
            )
            .bind(kinds)
            .bind(versions)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| WorkflowError::Storage(e.to_string()))?;
            rows.into_iter().map(row_to_spec).collect()
        }

        async fn list_active(
            &self,
            category: Option<&str>,
        ) -> Result<Vec<WorkflowSpec>, WorkflowError> {
            active_rows_in(&self.pool, category).await
        }

        async fn list_versions(&self, kind: &str) -> Result<Vec<WorkflowSpec>, WorkflowError> {
            let rows: Vec<Row> = sqlx::query_as(
                "SELECT kind, version, status, label, description, category,
                        subject_kinds, steps, metadata_schema, entitlements, metadata,
                        on_complete_create, owning_team, authoring_job_id, created_at
                 FROM workflows
                 WHERE kind = $1
                 ORDER BY version",
            )
            .bind(kind)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| WorkflowError::Storage(e.to_string()))?;
            rows.into_iter().map(row_to_spec).collect()
        }

        async fn lineage_names(&self) -> Result<Vec<String>, WorkflowError> {
            sqlx::query_scalar(
                "SELECT kind FROM workflows GROUP BY kind ORDER BY kind COLLATE \"C\"",
            )
            .fetch_all(&self.pool)
            .await
            .map_err(|e| WorkflowError::Storage(e.to_string()))
        }

        async fn row_authors(&self) -> Result<Vec<RowAuthor>, WorkflowError> {
            let rows: Vec<(String, i32, String)> = sqlx::query_as(
                "SELECT kind, version, created_by FROM workflows
                 ORDER BY kind COLLATE \"C\", version",
            )
            .fetch_all(&self.pool)
            .await
            .map_err(|e| WorkflowError::Storage(e.to_string()))?;
            Ok(rows
                .into_iter()
                .map(|(kind, version, created_by)| RowAuthor {
                    kind,
                    version,
                    created_by,
                })
                .collect())
        }

        /// One query, the publish judge's own (`passkey_baselines`), read
        /// on a pooled connection rather than inside a publish's write.
        async fn passkey_baseline_rows(&self) -> Result<Vec<WorkflowSpec>, WorkflowError> {
            let mut conn = self
                .pool
                .acquire()
                .await
                .map_err(|e| WorkflowError::Storage(e.to_string()))?;
            passkey_baselines(&mut conn).await
        }

        async fn create_draft(
            &self,
            mut spec: WorkflowSpec,
            actor: &boss_core::actor::ActorId,
            now: DateTime<Utc>,
        ) -> Result<WorkflowSpec, WorkflowError> {
            let mut tx = self
                .pool
                .begin()
                .await
                .map_err(|e| WorkflowError::Storage(e.to_string()))?;

            let next = next_version(&mut tx, &spec.kind).await?;

            spec.version = next;
            spec.status = WorkflowStatus::Draft;
            spec.created_at = now;

            let subject_kinds_json = serde_json::to_value(&spec.subject_kinds)
                .map_err(|e| WorkflowError::Invalid(e.to_string()))?;
            let steps_json = serde_json::to_value(&spec.steps)
                .map_err(|e| WorkflowError::Invalid(e.to_string()))?;
            let on_complete_create_json = serde_json::to_value(&spec.on_complete_create)
                .map_err(|e| WorkflowError::Invalid(e.to_string()))?;

            // `created_by` is the discriminator bootstrap_reconcile uses:
            // it republishes the code default over any row that reads
            // 'bootstrap', and preserves anything else. The column
            // defaults to 'bootstrap', and this INSERT used to omit it —
            // so a workflow published through the API was stamped as if
            // the platform seed had written it, and the next boot
            // silently republished the code default over the operator's
            // edit.
            //
            // That is not hypothetical. Two protocol edits on 2026-08-14
            // — a `satisfied` terminal added to `user-feedback` v8 and to
            // `ship-a-change` v4 — were gone by the next day, both kinds
            // bumped one version with the terminal absent, and nobody
            // noticed for a day. `approval`, edited the same way but
            // absent from platform_workflows(), kept its edits, which is
            // what isolated the cause (68331085).
            //
            // Stamping the ACTOR makes the write mean what it says: a
            // person or agent published this, so reconcile preserves it.
            // Same posture `publish_authored` already had with
            // `job-<id>`; this closes the gap for the plain path.
            let created_by = actor.to_string();
            sqlx::query(
                "INSERT INTO workflows
                    (kind, version, status, label, description, category,
                     subject_kinds, steps, metadata_schema, entitlements, metadata,
                     on_complete_create, owning_team, authoring_job_id, created_by,
                     created_at)
                 VALUES ($1, $2, 'draft', $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
            )
            .bind(&spec.kind)
            .bind(spec.version)
            .bind(&spec.label)
            .bind(&spec.description)
            .bind(&spec.category)
            .bind(&subject_kinds_json)
            .bind(&steps_json)
            .bind(&spec.metadata_schema)
            .bind(&spec.entitlements)
            .bind(&spec.metadata)
            .bind(&on_complete_create_json)
            .bind(&spec.owning_team)
            .bind(spec.authoring_job_id)
            .bind(&created_by)
            .bind(spec.created_at)
            .execute(&mut *tx)
            .await
            .map_err(|e| WorkflowError::Storage(e.to_string()))?;

            let event = crate::events::workflow_registry_event(
                crate::events::WORKFLOW_DRAFT_SAVED,
                actor,
                &spec,
            );
            boss_events::outbox::record_event_in_tx(&mut tx, &event)
                .await
                .map_err(WorkflowError::Storage)?;

            tx.commit()
                .await
                .map_err(|e| WorkflowError::Storage(e.to_string()))?;
            Ok(spec)
        }

        async fn publish_guarded(
            &self,
            kind: &str,
            guard: PublishGuard<'_>,
            actor: &boss_core::actor::ActorId,
            _now: DateTime<Utc>,
        ) -> Result<WorkflowSpec, WorkflowError> {
            let snapshot = self.publication_coverage.read().await?;
            let mut tx = self
                .pool
                .begin()
                .await
                .map_err(|e| WorkflowError::Storage(e.to_string()))?;
            publication_fence(&mut tx).await?;

            // Pick the latest draft — the full row, not just the
            // version: the event payload is the promoted spec, and
            // it must come from data read INSIDE this transaction
            // (a post-commit re-fetch could observe a concurrent
            // writer and record a spec the flip never produced).
            //
            // FOR UPDATE (the review of car 06973644, finding A): the
            // row this publish promotes is locked before anything is
            // retired. Read unlocked, a discard holding the draft's
            // lock deleted it underneath — the flip below updated 0
            // rows, the retire had already landed, and the commit left
            // the kind with NO active version beside a
            // `jobs.kind.published` fact for a row that was gone. Now
            // a publish that waits on a discard reads the row as the
            // discard left it: gone, and refused as nothing to publish.
            let draft: Option<Row> = sqlx::query_as(
                "SELECT kind, version, status, label, description, category,
                        subject_kinds, steps, metadata_schema, entitlements, metadata,
                        on_complete_create, owning_team, authoring_job_id, created_at
                 FROM workflows
                 WHERE kind = $1 AND status = 'draft'
                 ORDER BY version DESC LIMIT 1
                 FOR UPDATE",
            )
            .bind(kind)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| WorkflowError::Storage(e.to_string()))?;

            let mut promoted = draft
                .map(row_to_spec)
                .transpose()?
                .ok_or_else(|| WorkflowError::NotFound(format!("no draft to publish: {kind}")))?;

            // The publish gate, inside the transaction and against
            // the row we are about to promote — not against whatever
            // a caller happened to hand us.
            let stations = self.held_station_roster(&mut tx, &promoted).await;
            stations.gate(&promoted)?;

            // The guard reads the same rows, under the same table lock
            // (`publication_fence`), so no publish can move the live row
            // between its judgement and this flip.
            let active = active_in_tx(&mut tx).await?;
            judge_publication(snapshot.as_ref(), &active, &promoted)?;
            self.gate_admission_duties_in(&mut tx, &active, &promoted)
                .await?;
            let baselines = passkey_baselines(&mut tx).await?;
            let routes = parent_routes_in(&mut tx, &stations, &baselines, &promoted).await;
            let published = went_live_in(&mut tx, kind).await?;
            let accepted =
                stations.gate_return_transition(&baselines, &published, &promoted, &routes)?;
            keeps_earlier_guarantees_in(&mut tx, &stations, &baselines, &promoted).await?;
            passkey_edges_fence(&mut tx).await?;
            guard(baselines, promoted.clone()).await?;

            // Retire any currently-active row.
            sqlx::query(
                "UPDATE workflows SET status = 'retired'
                 WHERE kind = $1 AND status = 'active'",
            )
            .bind(kind)
            .execute(&mut *tx)
            .await
            .map_err(|e| WorkflowError::Storage(e.to_string()))?;

            // Promote the draft — exactly the one row read above, and
            // still a draft. Anything but one row refuses, and the
            // dropped transaction rolls the retire back with it: a
            // `jobs.kind.published` fact is recorded only beside the
            // row it describes (finding A; unreachable under the lock
            // above, and refused rather than trusted to stay so).
            let flipped = sqlx::query(
                "UPDATE workflows SET status = 'active'
                 WHERE kind = $1 AND version = $2 AND status = 'draft'",
            )
            .bind(kind)
            .bind(promoted.version)
            .execute(&mut *tx)
            .await
            .map_err(|e| WorkflowError::Storage(e.to_string()))?;
            if flipped.rows_affected() != 1 {
                return Err(WorkflowError::Conflict(format!(
                    "{kind} v{} was not a draft when the publish reached it — \
                     nothing was retired or published",
                    promoted.version
                )));
            }
            promoted.status = WorkflowStatus::Active;

            let event = record_acceptance(
                crate::events::workflow_registry_event(
                    crate::events::WORKFLOW_PUBLISHED,
                    actor,
                    &promoted,
                ),
                &accepted,
            );
            boss_events::outbox::record_event_in_tx(&mut tx, &event)
                .await
                .map_err(WorkflowError::Storage)?;

            tx.commit()
                .await
                .map_err(|e| WorkflowError::Storage(e.to_string()))?;

            Ok(promoted)
        }

        async fn retire(
            &self,
            kind: &str,
            actor: &boss_core::actor::ActorId,
            _now: DateTime<Utc>,
        ) -> Result<(), WorkflowError> {
            let mut tx = self
                .pool
                .begin()
                .await
                .map_err(|e| WorkflowError::Storage(e.to_string()))?;

            // Read the active row first — the event payload is the
            // retired spec, and the idempotent no-op path (nothing
            // active) must record nothing. At most one row can be
            // active per kind (partial unique index).
            let active: Option<Row> = sqlx::query_as(
                "SELECT kind, version, status, label, description, category,
                        subject_kinds, steps, metadata_schema, entitlements, metadata,
                        on_complete_create, owning_team, authoring_job_id, created_at
                 FROM workflows
                 WHERE kind = $1 AND status = 'active'",
            )
            .bind(kind)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| WorkflowError::Storage(e.to_string()))?;

            let Some(row) = active else {
                // Idempotent — nothing to do, so nothing to record.
                return Ok(());
            };
            let mut spec = row_to_spec(row)?;

            // Fenced only implicitly (backlog c00f305a): this UPDATE's ROW
            // EXCLUSIVE lock conflicts with `publication_fence`'s SHARE ROW
            // EXCLUSIVE, so it waits out a guarded publish's guard window.
            sqlx::query(
                "UPDATE workflows SET status = 'retired'
                 WHERE kind = $1 AND status = 'active'",
            )
            .bind(kind)
            .execute(&mut *tx)
            .await
            .map_err(|e| WorkflowError::Storage(e.to_string()))?;
            spec.status = WorkflowStatus::Retired;

            let event = crate::events::workflow_registry_event(
                crate::events::WORKFLOW_RETIRED,
                actor,
                &spec,
            );
            boss_events::outbox::record_event_in_tx(&mut tx, &event)
                .await
                .map_err(WorkflowError::Storage)?;

            tx.commit()
                .await
                .map_err(|e| WorkflowError::Storage(e.to_string()))?;
            Ok(())
        }

        async fn discard_draft(
            &self,
            kind: &str,
            version: i32,
            actor: &boss_core::actor::ActorId,
            now: DateTime<Utc>,
        ) -> Result<(), WorkflowError> {
            let mut tx = self
                .pool
                .begin()
                .await
                .map_err(|e| WorkflowError::Storage(e.to_string()))?;

            // Publication takes the broad table fence before its draft row.
            // Match that order: row-first discard then DELETE's table lock
            // formed a real cycle with publication (G3 gate 08bd2312).
            publication_fence(&mut tx).await?;

            // Read first: the refusal must say what the row IS (a typo
            // must read as NotFound, history as Conflict — never as a
            // silent no-op), and the discard event's payload is the
            // spec being removed. FOR UPDATE, so the status judged here
            // is the status deleted: a publish that already holds the
            // row makes this read wait and then see it active. The
            // row lock protects the DISCARD; the preceding common table
            // fence orders publication before either path takes a row.
            // Publication still keeps its one-row promotion check as a
            // backstop (review of car 06973644, finding A).
            let found: Option<Row> = sqlx::query_as(
                "SELECT kind, version, status, label, description, category,
                        subject_kinds, steps, metadata_schema, entitlements, metadata,
                        on_complete_create, owning_team, authoring_job_id, created_at
                 FROM workflows
                 WHERE kind = $1 AND version = $2
                 FOR UPDATE",
            )
            .bind(kind)
            .bind(version)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| WorkflowError::Storage(e.to_string()))?;

            let Some(row) = found else {
                return Err(WorkflowError::NotFound(format!("{kind} v{version}")));
            };
            let spec = row_to_spec(row)?;
            if spec.status != WorkflowStatus::Draft {
                return Err(WorkflowError::Conflict(format!(
                    "{kind} v{version} is {:?}, not a draft — an active or retired \
                     version is history; only a draft (which admitted nothing) can \
                     be discarded",
                    spec.status
                )));
            }

            // THE PIN CHECK DECIDES HERE, inside the transaction that
            // deletes (backlog ce8b7d66). The route asks the jobs port
            // first so every adapter answers; that read and this delete
            // used to be two transactions, and a packet committed
            // between them was left pinned to a number with no protocol.
            // Same statement as the port's, same sentence as the route's.
            // An admission still in flight holds `FOR KEY SHARE` on this
            // row, so the `FOR UPDATE` above waited for its commit and
            // this count sees it; one that comes after waits on this
            // transaction and is refused once it commits (part 4).
            let pinned = crate::postgres::pinned_to_workflow(&mut *tx, kind, version)
                .await
                .map_err(|e| WorkflowError::Storage(e.to_string()))?;
            if pinned.count > 0 {
                return Err(WorkflowError::Conflict(
                    pinned.discard_refusal(kind, version),
                ));
            }

            // The one DELETE the append-only registry permits: a draft
            // admitted nothing, so removing it rewrites no packet's
            // history — and the discard itself goes on the record in
            // the same transaction.
            let deleted = sqlx::query(
                "DELETE FROM workflows WHERE kind = $1 AND version = $2 AND status = 'draft'",
            )
            .bind(kind)
            .bind(version)
            .execute(&mut *tx)
            .await
            .map_err(|e| WorkflowError::Storage(e.to_string()))?;
            if deleted.rows_affected() != 1 {
                // Unreachable under the row lock above; refused rather
                // than recorded, because a discard event and a spent
                // number for a row still standing would be a false record.
                return Err(WorkflowError::Conflict(format!(
                    "{kind} v{version} was not a draft when the discard reached it"
                )));
            }

            // The number stays spent: `next_version` reads this table,
            // so the next draft of this kind can never take it
            // (backlog ce8b7d66).
            sqlx::query(
                "INSERT INTO workflow_discarded_versions
                    (kind, version, discarded_at, discarded_by)
                 VALUES ($1, $2, $3, $4)
                 ON CONFLICT (kind, version) DO NOTHING",
            )
            .bind(kind)
            .bind(version)
            .bind(now)
            .bind(actor.to_string())
            .execute(&mut *tx)
            .await
            .map_err(|e| WorkflowError::Storage(e.to_string()))?;

            let event = crate::events::workflow_registry_event(
                crate::events::WORKFLOW_DRAFT_DISCARDED,
                actor,
                &spec,
            );
            boss_events::outbox::record_event_in_tx(&mut tx, &event)
                .await
                .map_err(WorkflowError::Storage)?;

            tx.commit()
                .await
                .map_err(|e| WorkflowError::Storage(e.to_string()))?;
            Ok(())
        }

        async fn reject_draft(
            &self,
            kind: &str,
            version: i32,
            actor: &boss_core::actor::ActorId,
            _now: DateTime<Utc>,
        ) -> Result<(), WorkflowError> {
            let mut tx = self
                .pool
                .begin()
                .await
                .map_err(|e| WorkflowError::Storage(e.to_string()))?;

            // The discard's order: the table fence publication takes,
            // then the row. A publish waiting behind this reads the row
            // rejected and finds nothing to promote; one ahead of it
            // leaves the row active, and this refuses it as history.
            publication_fence(&mut tx).await?;
            let found: Option<Row> = sqlx::query_as(
                "SELECT kind, version, status, label, description, category,
                        subject_kinds, steps, metadata_schema, entitlements, metadata,
                        on_complete_create, owning_team, authoring_job_id, created_at
                 FROM workflows
                 WHERE kind = $1 AND version = $2
                 FOR UPDATE",
            )
            .bind(kind)
            .bind(version)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| WorkflowError::Storage(e.to_string()))?;
            let Some(row) = found else {
                return Err(WorkflowError::NotFound(format!("{kind} v{version}")));
            };
            let mut spec = row_to_spec(row)?;
            match spec.status {
                // Idempotent — nothing to do, so nothing to record.
                WorkflowStatus::Rejected => return Ok(()),
                WorkflowStatus::Draft => {}
                other => {
                    return Err(WorkflowError::Conflict(
                        crate::port::PinnedJobs::reject_history(kind, version, other.as_str()),
                    ));
                }
            }

            // Counted inside this transaction, under the row lock an
            // admission's `FOR KEY SHARE` waits on, as the discard's
            // count is (backlog ce8b7d66, part 4).
            let pinned = crate::postgres::pinned_to_workflow(&mut *tx, kind, version)
                .await
                .map_err(|e| WorkflowError::Storage(e.to_string()))?;
            if pinned.count == 0 {
                return Err(WorkflowError::Conflict(
                    crate::port::PinnedJobs::reject_needs_traffic(kind, version),
                ));
            }

            let flipped = sqlx::query(
                "UPDATE workflows SET status = 'rejected'
                 WHERE kind = $1 AND version = $2 AND status = 'draft'",
            )
            .bind(kind)
            .bind(version)
            .execute(&mut *tx)
            .await
            .map_err(|e| WorkflowError::Storage(e.to_string()))?;
            if flipped.rows_affected() != 1 {
                // Unreachable under the row lock; refused rather than
                // recorded, as the discard's and the publish's are.
                return Err(WorkflowError::Conflict(format!(
                    "{kind} v{version} was not a draft when the reject reached it"
                )));
            }
            spec.status = WorkflowStatus::Rejected;

            let event = crate::events::workflow_registry_event(
                crate::events::WORKFLOW_DRAFT_REJECTED,
                actor,
                &spec,
            );
            boss_events::outbox::record_event_in_tx(&mut tx, &event)
                .await
                .map_err(WorkflowError::Storage)?;

            tx.commit()
                .await
                .map_err(|e| WorkflowError::Storage(e.to_string()))?;
            Ok(())
        }

        async fn publish_authored_guarded(
            &self,
            mut spec: WorkflowSpec,
            authoring_job_id: JobId,
            guard: PublishGuard<'_>,
            actor: &boss_core::actor::ActorId,
            now: DateTime<Utc>,
        ) -> Result<WorkflowSpec, WorkflowError> {
            let snapshot = self.publication_coverage.read().await?;
            let mut tx = self
                .pool
                .begin()
                .await
                .map_err(|e| WorkflowError::Storage(e.to_string()))?;
            publication_fence(&mut tx).await?;

            // Same gate as `publish`, read as it reads it: through the
            // transaction, after the fence. The roster names the parent
            // whose live routes accept a raised return contract, so one
            // read before the fence could accept a child on the routes
            // of a parent it had left while this publication waited
            // (review 154383f8 F3).
            let stations = self.held_station_roster(&mut tx, &spec).await;
            stations.gate(&spec)?;

            let active = active_in_tx(&mut tx).await?;
            judge_publication(snapshot.as_ref(), &active, &spec)?;
            self.gate_admission_duties_in(&mut tx, &active, &spec)
                .await?;
            let baselines = passkey_baselines(&mut tx).await?;
            let routes = parent_routes_in(&mut tx, &stations, &baselines, &spec).await;
            let published = went_live_in(&mut tx, &spec.kind).await?;
            let accepted =
                stations.gate_return_transition(&baselines, &published, &spec, &routes)?;
            keeps_earlier_guarantees_in(&mut tx, &stations, &baselines, &spec).await?;
            passkey_edges_fence(&mut tx).await?;
            guard(baselines, spec.clone()).await?;

            // Compute next version inside the transaction so a
            // concurrent publish can't race us into a duplicate.
            let next = next_version(&mut tx, &spec.kind).await?;

            spec.version = next;
            spec.status = WorkflowStatus::Active;
            spec.created_at = now;
            spec.authoring_job_id = Some(*authoring_job_id.inner().as_uuid());

            // Retire any existing active row of this kind first —
            // the partial unique index demands at most one Active.
            sqlx::query(
                "UPDATE workflows SET status = 'retired'
                 WHERE kind = $1 AND status = 'active'",
            )
            .bind(&spec.kind)
            .execute(&mut *tx)
            .await
            .map_err(|e| WorkflowError::Storage(e.to_string()))?;

            let event = record_acceptance(
                crate::events::workflow_registry_event(
                    crate::events::WORKFLOW_PUBLISHED,
                    actor,
                    &spec,
                ),
                &accepted,
            );
            insert_authored(&mut tx, &spec, authoring_job_id, &event).await?;

            tx.commit()
                .await
                .map_err(|e| WorkflowError::Storage(e.to_string()))?;

            Ok(spec)
        }

        async fn bootstrap_reconcile(
            &self,
            defaults: &[WorkflowSpec],
            actor: &boss_core::actor::ActorId,
            now: DateTime<Utc>,
        ) -> Result<KindReconcileStats, WorkflowError> {
            // Dedicated row shape that includes the bootstrap
            // discriminator alongside the body. The non-reconcile
            // read paths above use `Row` (which doesn't carry
            // `created_by`) so reconcile is the only caller that
            // needs this struct.
            #[derive(sqlx::FromRow)]
            struct ReconcileRow {
                kind: String,
                version: i32,
                status: String,
                label: String,
                description: Option<String>,
                category: String,
                subject_kinds: serde_json::Value,
                steps: sqlx::types::Json<Box<serde_json::value::RawValue>>,
                metadata_schema: serde_json::Value,
                entitlements: serde_json::Value,
                metadata: serde_json::Value,
                on_complete_create: serde_json::Value,
                owning_team: String,
                authoring_job_id: Option<Uuid>,
                created_at: DateTime<Utc>,
                created_by: String,
            }

            let mut stats = KindReconcileStats::default();
            let step_types = crate::step_registry::StepRegistry::v1();
            // Fenced only implicitly (backlog c00f305a): each INSERT and
            // UPDATE below takes ROW EXCLUSIVE on `workflows`, which waits
            // out `publication_fence`'s SHARE ROW EXCLUSIVE.

            for default in defaults {
                // Platform seeding sets rows ACTIVE, so it answers to
                // the publish gate too. An unviable default is refused
                // here rather than seeded and quarantined at the next
                // boot.
                if let Err(problems) = crate::workflow_lint::gate_active_with(default, &step_types)
                {
                    tracing::error!(
                        kind = %default.kind,
                        problems = %problems.iter().map(|p| p.to_string()).collect::<Vec<_>>().join("; "),
                        "platform Workflow default fails the viability lint — refusing to seed it"
                    );
                    stats.rejected += 1;
                    continue;
                }

                let row: Option<ReconcileRow> = sqlx::query_as(
                    "SELECT kind, version, status, label, description, category,
                            subject_kinds, steps, metadata_schema, entitlements, metadata,
                            on_complete_create, owning_team, authoring_job_id, created_at,
                            created_by
                     FROM workflows
                     WHERE kind = $1 AND status = 'active'",
                )
                .bind(&default.kind)
                .fetch_optional(&self.pool)
                .await
                .map_err(|e| WorkflowError::Storage(e.to_string()))?;

                match row {
                    None => {
                        // Insert as v1, active, bootstrap-owned —
                        // in a transaction so the published event
                        // records with the row it describes.
                        let subject_kinds_json = serde_json::to_value(&default.subject_kinds)
                            .map_err(|e| WorkflowError::Invalid(e.to_string()))?;
                        let steps_json = serde_json::to_value(&default.steps)
                            .map_err(|e| WorkflowError::Invalid(e.to_string()))?;
                        let on_complete_create_json =
                            serde_json::to_value(&default.on_complete_create)
                                .map_err(|e| WorkflowError::Invalid(e.to_string()))?;

                        let mut tx = self
                            .pool
                            .begin()
                            .await
                            .map_err(|e| WorkflowError::Storage(e.to_string()))?;

                        if !self.default_keeps_duties_in(&mut tx, default).await? {
                            stats.rejected += 1;
                            continue;
                        }

                        // 1 on a kind that never had a row; above every
                        // spent number otherwise (backlog ce8b7d66).
                        let mut inserted = default.clone();
                        inserted.version = next_version(&mut tx, &default.kind).await?;
                        inserted.status = WorkflowStatus::Active;
                        inserted.created_at = now;

                        sqlx::query(
                            "INSERT INTO workflows
                                (kind, version, status, label, description, category,
                                 subject_kinds, steps, metadata_schema, entitlements, metadata,
                                 on_complete_create, owning_team, authoring_job_id,
                                 created_by, created_at)
                             VALUES ($1, $14, 'active', $2, $3, $4, $5, $6, $7, $8, $9,
                                     $10, $11, $12, 'bootstrap', $13)",
                        )
                        .bind(&default.kind)
                        .bind(&default.label)
                        .bind(&default.description)
                        .bind(&default.category)
                        .bind(&subject_kinds_json)
                        .bind(&steps_json)
                        .bind(&default.metadata_schema)
                        .bind(&default.entitlements)
                        .bind(&default.metadata)
                        .bind(&on_complete_create_json)
                        .bind(&default.owning_team)
                        .bind(default.authoring_job_id)
                        .bind(now)
                        .bind(inserted.version)
                        .execute(&mut *tx)
                        .await
                        .map_err(|e| WorkflowError::Storage(e.to_string()))?;

                        let event = crate::events::workflow_registry_event(
                            crate::events::WORKFLOW_PUBLISHED,
                            actor,
                            &inserted,
                        );
                        boss_events::outbox::record_event_in_tx(&mut tx, &event)
                            .await
                            .map_err(WorkflowError::Storage)?;

                        tx.commit()
                            .await
                            .map_err(|e| WorkflowError::Storage(e.to_string()))?;

                        stats.inserted += 1;
                    }
                    Some(reconcile_row) => {
                        let version = reconcile_row.version;
                        let created_by = reconcile_row.created_by.clone();
                        let body = Row {
                            kind: reconcile_row.kind,
                            version: reconcile_row.version,
                            status: reconcile_row.status,
                            label: reconcile_row.label,
                            description: reconcile_row.description,
                            category: reconcile_row.category,
                            subject_kinds: reconcile_row.subject_kinds,
                            steps: reconcile_row.steps,
                            metadata_schema: reconcile_row.metadata_schema,
                            entitlements: reconcile_row.entitlements,
                            metadata: reconcile_row.metadata,
                            on_complete_create: reconcile_row.on_complete_create,
                            owning_team: reconcile_row.owning_team,
                            authoring_job_id: reconcile_row.authoring_job_id,
                            created_at: reconcile_row.created_at,
                        };
                        let existing = row_to_spec(body)?;
                        if created_by == BOOTSTRAP_AUTHOR {
                            if !kind_body_matches(&existing, default) {
                                // Publish a NEW version and retire the
                                // live one. This used to UPDATE the body
                                // in place and keep the version, so a Job
                                // pinned to that version silently began
                                // resolving a spec it never agreed to —
                                // which stranded in-flight Jobs whose
                                // materialized steps no longer matched
                                // the predicates closure now depended on.
                                let subject_kinds_json =
                                    serde_json::to_value(&default.subject_kinds)
                                        .map_err(|e| WorkflowError::Invalid(e.to_string()))?;
                                let steps_json = serde_json::to_value(&default.steps)
                                    .map_err(|e| WorkflowError::Invalid(e.to_string()))?;
                                let on_complete_create_json =
                                    serde_json::to_value(&default.on_complete_create)
                                        .map_err(|e| WorkflowError::Invalid(e.to_string()))?;

                                let mut tx = self
                                    .pool
                                    .begin()
                                    .await
                                    .map_err(|e| WorkflowError::Storage(e.to_string()))?;

                                if !self.default_keeps_duties_in(&mut tx, default).await? {
                                    stats.rejected += 1;
                                    continue;
                                }

                                // Retire first: `workflows_one_active_per_kind`
                                // is a unique index over active rows, so the
                                // two cannot both be active even mid-transaction.
                                sqlx::query(
                                    "UPDATE workflows SET status = 'retired'
                                     WHERE kind = $1 AND version = $2",
                                )
                                .bind(&default.kind)
                                .bind(version)
                                .execute(&mut *tx)
                                .await
                                .map_err(|e| WorkflowError::Storage(e.to_string()))?;

                                let next = next_version(&mut tx, &default.kind).await?;

                                sqlx::query(
                                    "INSERT INTO workflows
                                        (kind, version, status, label, description, category,
                                         subject_kinds, steps, metadata_schema, entitlements,
                                         metadata, on_complete_create, owning_team,
                                         authoring_job_id, created_by, created_at)
                                     VALUES ($1, $2, 'active', $3, $4, $5, $6, $7, $8, $9,
                                             $10, $11, $12, NULL, 'bootstrap', $13)",
                                )
                                .bind(&default.kind)
                                .bind(next)
                                .bind(&default.label)
                                .bind(&default.description)
                                .bind(&default.category)
                                .bind(&subject_kinds_json)
                                .bind(&steps_json)
                                .bind(&default.metadata_schema)
                                .bind(&default.entitlements)
                                .bind(&default.metadata)
                                .bind(&on_complete_create_json)
                                .bind(&default.owning_team)
                                .bind(now)
                                .execute(&mut *tx)
                                .await
                                .map_err(|e| WorkflowError::Storage(e.to_string()))?;

                                let mut published = default.clone();
                                published.version = next;
                                published.status = WorkflowStatus::Active;
                                published.created_at = now;
                                published.authoring_job_id = None;
                                let event = crate::events::workflow_registry_event(
                                    crate::events::WORKFLOW_PUBLISHED,
                                    actor,
                                    &published,
                                );
                                boss_events::outbox::record_event_in_tx(&mut tx, &event)
                                    .await
                                    .map_err(WorkflowError::Storage)?;

                                tx.commit()
                                    .await
                                    .map_err(|e| WorkflowError::Storage(e.to_string()))?;

                                stats.republished += 1;
                            } else {
                                stats.unchanged += 1;
                            }
                        } else {
                            stats.preserved += 1;
                        }
                    }
                }
            }

            Ok(stats)
        }
    }
}

#[cfg(feature = "postgres")]
pub(crate) use pg::active_rows_in as active_workflow_rows_in;
#[cfg(feature = "postgres")]
pub(crate) use pg::active_workflow_in;
#[cfg(feature = "postgres")]
pub(crate) use pg::went_live_in;
#[cfg(feature = "postgres")]
pub(crate) use pg::workflow_version_in;
#[cfg(feature = "postgres")]
pub use pg::{PgWorkflows, passkey_baselines, passkey_edges_fence};

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {

    /// EXECUTOR CLASS (backlog 9ca41c08, design 393bdef6): a declared
    /// class wins; otherwise the facts a row already carries decide — an
    /// `agent` block is an agent, `human_only` is a person, and a kind
    /// the dispatcher completes itself (StepType `Completion` of
    /// `agent`, `external` or `auto-on-materialize` — `agent` there
    /// means the DISPATCHER, the naming trap at step_registry.rs) is a
    /// machine. Anything else is a person.
    #[test]
    fn a_steps_executor_class_is_declared_or_read_off_the_row() {
        use super::ExecutorClass::{Agent, Human, Machine};
        let types = crate::step_registry::StepRegistry::v1();
        let step = |kind: &str| super::StepSpec {
            title: "s".into(),
            kind: kind.into(),
            ..Default::default()
        };
        assert_eq!(step("task").executor_class(&types), Human);
        assert_eq!(step("demand-gate").executor_class(&types), Machine);
        assert_eq!(step("trigger").executor_class(&types), Machine);
        assert_eq!(step("no-such-kind").executor_class(&types), Human);
        let agent = super::StepSpec {
            agent: Some(crate::agent_spec::AgentSpec {
                profile: "builder".into(),
                model: "opus-5".into(),
                budget_usd: 1.0,
                effort: crate::agent_spec::Effort::Medium,
                executor_provenance: Default::default(),
            }),
            ..step("task")
        };
        assert_eq!(agent.executor_class(&types), Agent);
        let human_only = super::StepSpec {
            metadata_defaults: serde_json::json!({ "human_only": true }),
            ..step("demand-gate")
        };
        assert_eq!(human_only.executor_class(&types), Human);
        let declared = super::StepSpec {
            executor_class: Some(Machine),
            ..agent.clone()
        };
        assert_eq!(declared.executor_class(&types), Machine);
        // On the wire it is one lowercase word, and absent when undeclared.
        let wire = serde_json::to_value(&declared).unwrap();
        assert_eq!(wire["executor_class"], serde_json::json!("machine"));
        assert!(
            serde_json::to_value(step("task"))
                .unwrap()
                .get("executor_class")
                .is_none()
        );
    }

    /// 228c9a7d: the outcome a close names is the first COMPLETED
    /// declared terminal, paired by sort_order — a skipped terminal, a
    /// completed non-terminal, and an index past the spec name nothing.
    #[test]
    fn a_closed_jobs_outcome_is_its_completed_terminals() {
        let step = |title: &str, outcome: Option<&str>| super::StepSpec {
            title: title.into(),
            terminal: outcome.map(|o| super::Terminal { outcome: o.into() }),
            ..Default::default()
        };
        let spec = super::WorkflowSpec::platform_seed(
            "ship-a-change",
            "Ship a change",
            "engineering",
            vec!["custom".into()],
            vec![
                step("review", None),
                step("merged", Some("merged")),
                step("disproved", Some("disproved")),
            ],
        );
        assert_eq!(spec.terminal_outcome_at(2), Some("disproved"));
        assert_eq!(spec.terminal_outcome_at(0), None);
        assert_eq!(spec.terminal_outcome_at(-1), None);
        assert_eq!(spec.terminal_outcome_at(3), None);
        // 6b23d135's shape: review completed, merged skipped, disproved
        // completed.
        assert_eq!(
            spec.completed_terminal_outcome([(0, true), (1, false), (2, true)]),
            Some("disproved")
        );
        assert_eq!(
            spec.completed_terminal_outcome([(0, true), (1, false), (2, false)]),
            None
        );
        // Two completed terminals name the FIRST by sort_order, whatever
        // order the caller read the steps in (5f99cd11: the PATCH repair
        // check's copy sorted and this one did not, so the two could
        // disagree on the same packet — the rule now owns the order).
        assert_eq!(
            spec.completed_terminal_outcome([(0, true), (1, true), (2, true)]),
            Some("merged")
        );
        assert_eq!(
            spec.completed_terminal_outcome([(2, true), (0, true), (1, true)]),
            Some("merged")
        );
    }

    /// The platform bundle says exactly what the code used to say.
    ///
    /// This is protocols-as-data Q4 made mechanical. David's answer:
    /// "moving `user-feedback` v10 from code to bundle must produce a
    /// row identical to the live v10 — not v11. If the loader publishes
    /// a new version instead of recognising the existing one, every
    /// in-flight packet keeps its old spec and the board grows a second
    /// lineage."
    ///
    /// It lives here rather than in tests/ because the builder it
    /// compares against is private and no longer reachable from
    /// `platform_workflows()` — it was removed from that list when the
    /// kind moved to the bundle, and it survives only as this test's
    /// expected value. Deleting it is safe once a release has gone by
    /// with this green; until then it is the proof.
    ///
    /// The length assertion is the load-bearing half, and it has
    /// already earned its keep: it went red the first time three kinds
    /// were removed from `platform_workflows()` against a bundle
    /// holding one. A kind that leaves the code without arriving in
    /// the bundle exists in neither place on a fresh deployment, and
    /// nothing else in the tree would have said so.
    /// The bundle's own kinds pass the same viability lint the code
    /// kinds do.
    ///
    /// `validate_all` is what proves a protocol can FINISH — that
    /// every terminal is reachable and no step is orphaned. Rust
    /// kinds got it via `platform_workflows_passes_validate_all`;
    /// until this existed nothing pointed it at the bundle, so a
    /// protocol authored as data had strictly less checking than one
    /// authored as a literal. Since 2026-09-11 there are no literals
    /// left, so this is the only home the property has — which is why
    /// the roster-side test was deleted rather than left asserting over
    /// an empty list.
    #[test]
    fn the_bundle_is_as_viable_as_the_code() {
        use crate::step_registry::StepRegistry;
        use crate::workflow_lint::validate_all;
        let bundled = crate::seed_loader::load_workflows(super::platform_bundle_path())
            .expect("the platform bundle parses");
        let registry = StepRegistry::v1();
        let findings = validate_all(&bundled, &registry);
        assert!(
            findings.is_empty(),
            "the platform bundle has viability findings: {findings:#?}"
        );
    }

    #[test]
    fn the_authoring_protocol_declares_conditional_publication_without_changing_the_default() {
        let bundled = crate::seed_loader::load_workflows(super::platform_bundle_path()).unwrap();
        let authoring = bundled
            .iter()
            .find(|spec| spec.kind == "workflow-design")
            .unwrap();
        let publish = authoring
            .steps
            .iter()
            .find(|step| step.title == "publish")
            .unwrap();
        let mode = publish
            .fields
            .iter()
            .find(|field| field.name == "insert_if_absent")
            .unwrap();
        assert_eq!(mode.field_type, "boolean");
        assert!(!mode.required, "existing authoring packets omit this field");
        assert!(
            publish.metadata_defaults.get("insert_if_absent").is_none(),
            "ordinary publication stays the default"
        );
        let spec = publish
            .fields
            .iter()
            .find(|field| field.name == "workflow_spec")
            .unwrap();
        assert!(spec.required);
        assert_eq!(spec.field_type, "object");
    }

    #[test]
    fn the_platform_bundle_matches_the_specs_it_replaced() {
        let bundle_path = super::platform_bundle_path();
        let bundled =
            crate::seed_loader::load_workflows(bundle_path).expect("the platform bundle parses");
        // Every kind that was converted from a Rust literal, by name.
        // Presence is checked for all of them; fidelity only for the
        // ones whose literal still exists.
        const CONVERTED: [&str; 8] = [
            "workflow-design",
            "regenerate-deployment",
            "backlog-item",
            "ship-a-change",
            // The last four out of `platform_workflows()`, 2026-09-11.
            "design-doc-review",
            "maintenance-backup",
            "maintenance-audit-integrity",
            "maintenance-ledger-replay",
        ];
        // `backlog-item` IS NOT HERE ANY MORE, and that is the point.
        //
        // A fidelity pin proves a MOVE was faithful; it is not a second
        // home for the protocol. `backlog-item` has been authored in
        // the bundle for several versions, and on 2026-09-09 it needed
        // a real protocol change — the design-review → build edge
        // af28e250 measured missing. Holding it here would have made
        // that edit a Rust edit, which is exactly backwards: "a new
        // protocol never touches Rust at all", and neither should a new
        // version of an old one. So the builder was deleted, as this
        // test's own note says is safe once a release has gone by
        // green (CLAUDE.md §9a: a pin is a holding action, not a
        // destination — prefer collapsing, and the copy it left held
        // no information the bundle did not).
        //
        // The presence half is kept for it by `CONVERTED` above, which
        // is the assertion that actually caught something.
        //
        // `ship-a-change` LEFT THE SAME WAY on 2026-09-15 (backlog
        // 0ccf23ec), for the same reason one version later. Its live row
        // had moved to v31 through operator publishes — a `settled`
        // outcome, a required `proof` field on `proven` (the machine-
        // probe rule, v22), a procedure on every step — while the pin
        // here still described the v14 shape, so the bundle file it
        // vouched for was the one copy that could NOT be brought level
        // with the deployment without editing Rust. The file now
        // carries the live row, the drift lint compares steps as well
        // as prose, and this literal held nothing the file does not.
        //
        // THE THREE `maintenance_spec` CHORES LEFT ON 2026-09-18 (backlog
        // 4f909642), a week and 133 landed trains after their move. Every
        // chore's `run` step now declares the automation that completes
        // it as its audience instead of a bare `platform-admin` role
        // (the shape that had the dispatcher nominate each one to the
        // agent alias), and that is a protocol change the literal would
        // have had to mirror in Rust — the same backwards edit that
        // retired the two above. The presence half stays in `CONVERTED`;
        // `platform_bundle_maintenance.rs` pins the new shape from the
        // bundle side, for every chore rather than the three that
        // happened to be literals.
        // workflow-design now evolves only in registry data. Its historical
        // Rust transcription was retired after the conditional field made
        // that move-fidelity copy a second authoring venue (69c8aee1).
        // Presence, no-shadow, viability and dispatch contracts remain.
        let expected = [regenerate_deployment_spec(), design_doc_review_spec()];
        // Every CONVERTED kind must still be here. This is the
        // load-bearing half and it has earned its keep: it went red
        // the first time three kinds were removed from
        // `platform_workflows()` against a bundle holding one. A kind
        // that leaves the code without arriving in the bundle exists
        // in neither place on a fresh deployment.
        //
        // Not a length equality any more, because the bundle is now
        // also where NEW platform kinds are authored — `design-doc` was
        // never a Rust literal and has no spec to be faithful to.
        // Requiring len() to match would mean every new protocol
        // authored as data had to be added to a list of things
        // converted FROM code, which is backwards: the whole direction
        // of travel is that a new protocol never touches Rust at all.
        for kind in CONVERTED {
            assert!(
                bundled.iter().any(|b| b.kind == kind),
                "`{kind}` was converted to the bundle and has gone missing from it"
            );
        }
        // …and nothing in the bundle may SHADOW a kind the code still
        // seeds. That is the other direction of the same guarantee: a
        // kind in both places gets its bundle row republished from
        // code by bootstrap_reconcile on every boot.
        for b in &bundled {
            assert!(
                !platform_workflows().iter().any(|p| p.kind == b.kind),
                "`{}` is in BOTH the bundle and platform_workflows() — bootstrap_reconcile \
                 will republish the code version over the bundle's on every boot",
                b.kind
            );
        }
        for want in &expected {
            let got = bundled
                .iter()
                .find(|b| b.kind == want.kind)
                .unwrap_or_else(|| {
                    panic!("`{}` left the code but is not in the bundle", want.kind)
                });
            assert_eq!(got.label, want.label, "{}: label", want.kind);
            assert_eq!(got.category, want.category, "{}: category", want.kind);
            assert_eq!(
                got.subject_kinds, want.subject_kinds,
                "{}: subject_kinds",
                want.kind
            );
            assert_eq!(
                got.owning_team, want.owning_team,
                "{}: owning_team",
                want.kind
            );

            // DESCRIPTION, METADATA AND THE TWO JSON CONTRACT COLUMNS —
            // added 2026-09-11 with the last four conversions, because
            // this test could not have caught the defect that made those
            // four worth moving. `maintenance_spec` put its prose in the
            // CATEGORY slot and left `description` NULL for all three
            // chores, and a conversion that carried that pairing across
            // faithfully would have matched on `category` while saying
            // the wrong thing. `metadata` carries `owner_role`, which is
            // what makes platform meta-work resolvable to a holder at
            // all; `metadata_schema` is a protocol's admission contract
            // (publish-request's four required keys) and `entitlements`
            // its policy hooks — neither was compared, so either could
            // have been dropped by a conversion in silence. The three
            // literals carry `department = "it"` since backlog a8458043
            // declared it on every platform row the bundle holds.
            assert_eq!(
                got.description, want.description,
                "{}: description — prose belongs in this column, and a conversion \
                 must carry it",
                want.kind
            );
            // `owner` is the station tree's (T6, backlog baac0b65): the
            // stable id of the station that owns the protocol, a tenant
            // fact the bundle row carries and the replaced literal never
            // did, judged by station_tree::validate_protocol_owners and
            // pinned in tests/station_tree.rs. Every other key matches.
            let mut got_metadata = got.metadata.clone();
            if let Some(m) = got_metadata.as_object_mut() {
                m.remove(crate::station_tree::OWNER_KEY);
            }
            assert_eq!(
                got_metadata, want.metadata,
                "{}: metadata (owner_role lives here)",
                want.kind
            );
            assert_eq!(
                got.metadata_schema, want.metadata_schema,
                "{}: metadata_schema — the Job's admission contract",
                want.kind
            );
            assert_eq!(
                got.entitlements, want.entitlements,
                "{}: entitlements — the Workflow's policy hooks",
                want.kind
            );

            // THE STEPS ARE THE PROTOCOL, AND THEY WERE NOT CHECKED.
            //
            // Until 2026-08-26 this test compared four scalars and
            // stopped. The bundle's own header claimed it "asserts each
            // row equals the spec it replaces, field for field", and
            // that was simply not true: step titles, `ready_when`
            // predicates, fields, sign-offs, terminals and metadata
            // defaults were all unchecked. A conversion could rewrite
            // the entire flow and still pass, because label and
            // category matched.
            //
            // That gap matters most exactly where the conversion order
            // says the risk is highest. `ship-a-change` carries 255
            // packets; a mistranscribed predicate there — `steps.gate
            // .done` where the spec says something stricter — would
            // survive this test AND the viability lint, which only asks
            // whether the flow is reachable, not whether it is the same
            // flow. Every future car would then run a protocol nobody
            // chose.
            //
            // Compared as JSON rather than by PartialEq so the failure
            // names the offending step and shows both sides, which is
            // what a transcription error needs in order to be fixable.
            //
            // A step's placement is the station tree's, as `owner` is
            // (sweep 2 of design c0ae096f, backlog baac0b65): `at` names
            // the station a step stands at and `fulfilled_by` its
            // hand-off, tenant facts the replaced literal never carried,
            // judged by station_tree::validate_protocol_subtree and pinned
            // in tests/station_tree.rs. Every other default matches.
            //
            // A step whose ONLY default is its placement had none in the
            // literal, so taking the placement out leaves `{}` where the
            // spec says null. That emptiness is this removal's own, and
            // only that is read as absent: a step naming no placement
            // keeps whatever it says, an authored `{}` included. Seven
            // regenerate-deployment steps stand at estate this way, and
            // gates 19dd0f21 and e4fdea5a went red on it (2026-12-12).
            let mut got_steps = serde_json::to_value(&got.steps).expect("bundle steps serialize");
            for step in got_steps.as_array_mut().into_iter().flatten() {
                let Some(defaults) = step
                    .get_mut("metadata_defaults")
                    .and_then(|d| d.as_object_mut())
                else {
                    continue;
                };
                let at = defaults.remove(crate::station_tree::AT_KEY);
                let hand_off = defaults.remove(crate::station_tree::FULFILLED_BY_KEY);
                if (at.is_some() || hand_off.is_some()) && defaults.is_empty() {
                    step["metadata_defaults"] = serde_json::Value::Null;
                }
            }
            let want_steps = serde_json::to_value(&want.steps).expect("spec steps serialize");
            assert_eq!(
                got_steps, want_steps,
                "{}: the bundle's steps differ from the spec they replaced. A conversion must \
                 change WHERE a protocol lives, never WHAT it says.",
                want.kind
            );
        }
    }
    use super::*;

    #[test]
    fn expand_metadata_substitutes_subject_fields_in_string_leaves() {
        let subject = Subject::new("account", "acc-bigseed-0042");
        let template = serde_json::json!({
            "account_id": "{subject.id}",
            "amount_cents": 420000,
            "currency": "USD",
            "line_items": [
                { "amount_cents": 240000, "description": "Pale Ale" },
                { "amount_cents": 180000, "description": "IPA" }
            ]
        });
        let expanded = expand_metadata(&template, &subject, &serde_json::json!({}), None);
        assert_eq!(
            expanded.get("account_id").and_then(|v| v.as_str()),
            Some("acc-bigseed-0042"),
            "subject.id should substitute into account_id"
        );
        // Non-template strings pass through verbatim.
        assert_eq!(
            expanded.get("currency").and_then(|v| v.as_str()),
            Some("USD")
        );
        // Non-string leaves pass through.
        assert_eq!(
            expanded.get("amount_cents").and_then(|v| v.as_i64()),
            Some(420000)
        );
        // Recursion through arrays + nested objects works.
        let lines = expanded
            .get("line_items")
            .and_then(|v| v.as_array())
            .unwrap();
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines[0].get("description").and_then(|v| v.as_str()),
            Some("Pale Ale")
        );
    }

    #[test]
    fn missing_filer_fields_names_the_step_and_field() {
        use boss_core::job::{FilledBy, StepField};
        // A review-shaped step: two filer fields, one executor field.
        // The filer supplied `title`, forgot `markdown`, and the
        // executor's `resolutions` is legitimately absent at create.
        let mut step = Step::new(JobId::new(), "review-design", "Answer the questions", 0);
        step.spec_slug = Some("review".into());
        step.fields = vec![
            StepField {
                required: true,
                filled_by: FilledBy::Filer,
                ..StepField::new("title", "string")
            },
            StepField {
                required: true,
                filled_by: FilledBy::Filer,
                ..StepField::new("markdown", "string")
            },
            StepField {
                required: true,
                ..StepField::new("resolutions", "array")
            },
        ];
        step.metadata = serde_json::json!({ "title": "Packet loss" });

        let missing = missing_filer_fields(std::slice::from_ref(&step));
        assert_eq!(
            missing,
            vec![("review".to_string(), "markdown".to_string())],
            "only the absent FILER field is named; executor fields stay create-legal"
        );

        // Supplied → clean.
        step.metadata = serde_json::json!({ "title": "Packet loss", "markdown": "# doc" });
        assert!(missing_filer_fields(std::slice::from_ref(&step)).is_empty());
    }

    #[test]
    fn missing_filer_fields_reads_null_and_unexpanded_tokens_as_missing() {
        use boss_core::job::{FilledBy, StepField};
        let mut step = Step::new(JobId::new(), "review-design", "Answer the questions", 0);
        step.spec_slug = Some("review".into());
        step.fields = vec![StepField {
            required: true,
            filled_by: FilledBy::Filer,
            ..StepField::new("markdown", "string")
        }];

        // An explicit null is not a value.
        step.metadata = serde_json::json!({ "markdown": null });
        assert_eq!(missing_filer_fields(std::slice::from_ref(&step)).len(), 1);

        // The binding idiom is `metadata_defaults = { markdown =
        // "{metadata.markdown}" }`, and expand_metadata leaves an
        // unmatched token LITERAL (its "visible bug report" contract).
        // At admission that literal is the report: the filer never
        // supplied the value, so it reads as missing rather than
        // riding to the reviewer as prose.
        step.metadata = serde_json::json!({ "markdown": "{metadata.markdown}" });
        assert_eq!(missing_filer_fields(std::slice::from_ref(&step)).len(), 1);

        // Real prose that merely CONTAINS a token is a value, not a
        // leftover binding — only a whole-string single token reads
        // as unexpanded.
        step.metadata =
            serde_json::json!({ "markdown": "Tokens like {metadata.x} expand at open." });
        assert!(missing_filer_fields(std::slice::from_ref(&step)).is_empty());
    }

    #[test]
    fn missing_filer_fields_checks_the_shape_of_a_structured_field() {
        use boss_core::job::{FilledBy, StepField};
        // The design-doc review: `questions` is a filer field whose
        // elements must each carry anchor, title and proposal. Eight
        // packets on 2026-09-04/05 were admitted with no `title` on
        // any element and rendered "nothing to review" — the same
        // outcome as no questions at all, so it is the same refusal.
        let mut step = Step::new(JobId::new(), "review-design", "Answer the questions", 0);
        step.spec_slug = Some("review".into());
        step.fields = vec![StepField {
            required: true,
            filled_by: FilledBy::Filer,
            item_keys: vec!["anchor".into(), "title".into(), "proposal".into()],
            ..StepField::new("questions", "array")
        }];

        // A title-less element is named by index and key.
        step.metadata = serde_json::json!({ "questions": [
            { "anchor": "Q1", "title": "first brick?", "proposal": "the cheap one" },
            { "anchor": "Q2", "proposal": "ship it" },
            { "anchor": "Q3", "title": "  ", "proposal": "ship it" },
        ]});
        assert_eq!(
            missing_filer_fields(std::slice::from_ref(&step)),
            vec![
                ("review".to_string(), "questions[1].title".to_string()),
                ("review".to_string(), "questions[2].title".to_string()),
            ],
            "each element missing a declared key is named; blank counts as missing"
        );

        // Not an array at all — prose where the tracker wants data —
        // is the original 2026-09-02 defect (questions written into
        // `detail`) and is refused by name.
        step.metadata = serde_json::json!({ "questions": "Q1: first brick? ship the cheap one" });
        assert_eq!(
            missing_filer_fields(std::slice::from_ref(&step)),
            vec![("review".to_string(), "questions (not an array)".to_string())]
        );

        // Absent stays the bare field name — presence first.
        step.metadata = serde_json::json!({});
        assert_eq!(
            missing_filer_fields(std::slice::from_ref(&step)),
            vec![("review".to_string(), "questions".to_string())]
        );

        // Well-shaped, and an EMPTY array, both admit: an empty array
        // is the filer's explicit "no open questions" (boss design
        // --no-questions writes exactly that), not an omission.
        step.metadata = serde_json::json!({ "questions": [
            { "anchor": "Q1", "title": "first brick?", "proposal": "the cheap one" },
        ]});
        assert!(missing_filer_fields(std::slice::from_ref(&step)).is_empty());
        step.metadata = serde_json::json!({ "questions": [] });
        assert!(missing_filer_fields(std::slice::from_ref(&step)).is_empty());
    }

    /// Backlog dfe749f9: a blank reason and two changes sent as one were
    /// both admitted, and refused only when the person signing completed.
    #[test]
    fn missing_filer_fields_refuses_a_blank_reason_and_a_list_where_one_object_is_owed() {
        use boss_core::job::{FilledBy, StepField};
        let mut step = Step::new(JobId::new(), "sign-off", "Sign it", 0);
        step.spec_slug = Some("authorise".into());
        step.fields = [("reason", "non-empty-string"), ("after", "object")]
            .map(|(name, kind)| StepField {
                required: true,
                filled_by: FilledBy::Filer,
                ..StepField::new(name, kind)
            })
            .to_vec();
        step.metadata = serde_json::json!({ "reason": "  ", "after": [{"a": 1}, {"b": 2}] });
        assert_eq!(
            missing_filer_fields(std::slice::from_ref(&step)),
            vec![
                (
                    "authorise".to_string(),
                    "reason (not of type non-empty-string)".to_string()
                ),
                (
                    "authorise".to_string(),
                    "after (not of type object)".to_string()
                ),
            ]
        );
        step.metadata = serde_json::json!({ "reason": "why", "after": {"a": 1} });
        assert!(missing_filer_fields(std::slice::from_ref(&step)).is_empty());
    }

    /// `item_one_of` at admission (design 26a89f11's file_refs arm): a
    /// required filer field whose element carries NONE of its one-of
    /// keys is missing its one choice, named as the alternatives. One
    /// is whole; which one is the filer's call.
    #[test]
    fn missing_filer_fields_names_an_element_with_none_of_its_one_of_keys() {
        use boss_core::job::{FilledBy, StepField};
        let mut step = Step::new(JobId::new(), "review-design", "Answer the questions", 0);
        step.spec_slug = Some("review".into());
        step.fields = vec![StepField {
            required: true,
            filled_by: FilledBy::Filer,
            item_keys: vec!["anchor".into()],
            item_one_of: vec!["html".into(), "file_ref".into()],
            ..StepField::new("exhibits", "array")
        }];
        step.metadata = serde_json::json!({ "exhibits": [
            { "anchor": "E1", "html": "<p>x</p>" },
            { "anchor": "E2", "file_ref": "f-1" },
            { "anchor": "E3", "html": " " },
        ]});
        assert_eq!(
            missing_filer_fields(std::slice::from_ref(&step)),
            vec![(
                "review".to_string(),
                "exhibits[2].(html|file_ref)".to_string()
            )]
        );
    }

    #[test]
    fn missing_filer_fields_ignores_optional_filer_fields() {
        use boss_core::job::{FilledBy, StepField};
        let mut step = Step::new(JobId::new(), "review-design", "Answer the questions", 0);
        step.fields = vec![StepField {
            filled_by: FilledBy::Filer,
            ..StepField::new("doc_path", "string")
        }];
        assert!(
            missing_filer_fields(std::slice::from_ref(&step)).is_empty(),
            "an optional filer field is advisory; only required ones gate admission"
        );
    }

    #[test]
    fn expand_metadata_handles_compound_template_strings() {
        // The bridge handlers accept `"PO-{subject.id}"` as the
        // po_id default — substitution must work mid-string, not
        // only when the entire value is a single token.
        let subject = Subject::new("vendor", "vnd-malt-001");
        let template = serde_json::json!({ "po_id": "PO-{subject.id}" });
        let expanded = expand_metadata(&template, &subject, &serde_json::json!({}), None);
        assert_eq!(
            expanded.get("po_id").and_then(|v| v.as_str()),
            Some("PO-vnd-malt-001")
        );
    }

    #[test]
    fn expand_metadata_carries_a_structured_job_value_whole_into_a_step() {
        // Defect 6f40b23f: a design review opened blank because the
        // question set could not reach the step. The plugin renders
        // `step.metadata.questions` when a packet carries its own
        // work; the spawn bound the questions onto the JOB, and this
        // expansion dropped them, because only scalars were in the
        // substitution table.
        let subject = Subject::new("custom", "docs/design/packet-loss.md");
        let job_meta = serde_json::json!({
            "questions": [
                {"anchor": "Q1", "title": "How do we detect a dropped packet?"},
                {"anchor": "Q2", "title": "Who is told, and how fast?"},
            ],
        });
        let template = serde_json::json!({ "questions": "{metadata.questions}" });
        let expanded = expand_metadata(&template, &subject, &job_meta, None);
        let got = expanded.get("questions").expect("questions present");
        assert!(
            got.is_array(),
            "the step must receive the ARRAY, not the literal token — it was {got:?}"
        );
        assert_eq!(got.as_array().map(Vec::len), Some(2));
        assert_eq!(
            got[1].get("anchor").and_then(|v| v.as_str()),
            Some("Q2"),
            "carried whole, not flattened or re-ordered"
        );
    }

    #[test]
    fn expand_metadata_carries_a_structured_value_that_is_an_object_too() {
        let subject = Subject::new("custom", "x");
        let job_meta = serde_json::json!({ "doc": {"title": "Packet loss", "words": 900} });
        let expanded = expand_metadata(
            &serde_json::json!({ "doc": "{metadata.doc}" }),
            &subject,
            &job_meta,
            None,
        );
        assert_eq!(
            expanded
                .get("doc")
                .and_then(|d| d.get("title"))
                .and_then(|v| v.as_str()),
            Some("Packet loss")
        );
    }

    #[test]
    fn expand_metadata_still_stringifies_scalars_exactly_as_before() {
        // The narrowing that keeps this change safe. A scalar token
        // must keep returning a STRING: `check_metadata_defaults_values`
        // type-checks the result against the StepType's declared field,
        // and every existing template was authored against this
        // behaviour.
        let subject = Subject::new("custom", "x");
        let job_meta = serde_json::json!({ "part_sku": "malt-2row", "count": 5 });
        let expanded = expand_metadata(
            &serde_json::json!({ "sku": "{metadata.part_sku}", "n": "{metadata.count}" }),
            &subject,
            &job_meta,
            None,
        );
        assert_eq!(
            expanded.get("sku").and_then(|v| v.as_str()),
            Some("malt-2row")
        );
        assert_eq!(
            expanded.get("n").and_then(|v| v.as_str()),
            Some("5"),
            "a number token stays a string — changing this would retype every existing default"
        );
    }

    #[test]
    fn expand_metadata_does_not_take_a_whole_value_for_a_concatenation() {
        // Two tokens in one string is string-building; there is no
        // whole-value reading of it, so it must fall through to
        // substitution (and an array, absent from the scalar table,
        // simply leaves its token alone rather than corrupting it).
        let subject = Subject::new("custom", "x");
        let job_meta = serde_json::json!({ "a": [1, 2], "b": "tail" });
        let expanded = expand_metadata(
            &serde_json::json!({ "joined": "{metadata.a}{metadata.b}" }),
            &subject,
            &job_meta,
            None,
        );
        assert_eq!(
            expanded.get("joined").and_then(|v| v.as_str()),
            Some("{metadata.a}tail"),
            "concatenation stays a string"
        );
    }

    #[test]
    fn expand_metadata_leaves_a_structured_token_alone_when_the_job_has_no_such_key() {
        let subject = Subject::new("custom", "x");
        let expanded = expand_metadata(
            &serde_json::json!({ "questions": "{metadata.questions}" }),
            &subject,
            &serde_json::json!({}),
            None,
        );
        assert_eq!(
            expanded.get("questions").and_then(|v| v.as_str()),
            Some("{metadata.questions}"),
            "an unbound token passes through verbatim, as every other unknown token does"
        );
    }

    #[test]
    fn expand_metadata_leaves_unknown_tokens_alone() {
        // No `{subject.X}` token = no rewrite. Unknown tokens
        // (e.g. `{job.id}` — a future syntax) pass through
        // verbatim so no false substitutions sneak in.
        let subject = Subject::new("account", "acc-1");
        let template = serde_json::json!({
            "literal": "literal value with no token",
            "future": "something {job.id} that we don't expand yet",
        });
        let expanded = expand_metadata(&template, &subject, &serde_json::json!({}), None);
        assert_eq!(
            expanded.get("literal").and_then(|v| v.as_str()),
            Some("literal value with no token")
        );
        assert_eq!(
            expanded.get("future").and_then(|v| v.as_str()),
            Some("something {job.id} that we don't expand yet")
        );
    }

    #[test]
    fn expand_metadata_substitutes_day_tokens_when_anchor_given() {
        let subject = Subject::new("location", "loc-brewery-brewhouse");
        let template = serde_json::json!({
            "period_start": "{day_minus_13}",
            "period_end": "{day}",
            "run_date": "{day_plus_1}",
        });
        let day = chrono::NaiveDate::from_ymd_opt(2025, 4, 14).unwrap();
        let expanded = expand_metadata(&template, &subject, &serde_json::json!({}), Some(day));
        assert_eq!(expanded["period_start"], "2025-04-01");
        assert_eq!(expanded["period_end"], "2025-04-14");
        assert_eq!(expanded["run_date"], "2025-04-15");
    }

    #[test]
    fn expand_metadata_leaves_day_tokens_literal_when_anchor_none() {
        // Live-API callers without a clock get literal pass-through.
        // The downstream handler will then error on the malformed
        // date — a loud failure beats a silent wallclock stamp.
        let subject = Subject::new("location", "loc-1");
        let template = serde_json::json!({
            "period_start": "{day_minus_13}",
        });
        let expanded = expand_metadata(&template, &subject, &serde_json::json!({}), None);
        assert_eq!(expanded["period_start"], "{day_minus_13}");
    }

    #[test]
    fn job_trigger_round_trips_through_json_with_defaults() {
        // Empty `on_complete_create` is the common case and must
        // not bloat the wire/DB shape — `skip_serializing_if` keeps
        // it absent from output rather than serializing `[]`.
        let mut spec = WorkflowSpec::platform_seed(
            "wholesale-order",
            "Wholesale Order",
            "sales",
            vec!["account".into()],
            Vec::new(),
        );
        let empty_json = serde_json::to_value(&spec).unwrap();
        assert!(empty_json.get("on_complete_create").is_none());

        // With a real trigger: a wholesale-order Job spawning an
        // invoice Job on the same Subject. Round-trips through JSON
        // including the default subject_source.
        spec.on_complete_create = vec![JobTrigger {
            kind: "invoice".to_string(),
            subject_source: "same".to_string(),
            metadata_seed: serde_json::json!({"source_kind": "wholesale-order"}),
        }];
        let with_trigger = serde_json::to_value(&spec).unwrap();
        assert_eq!(with_trigger["on_complete_create"][0]["kind"], "invoice");
        assert_eq!(
            with_trigger["on_complete_create"][0]["subject_source"],
            "same"
        );

        // Missing subject_source decodes to "same" via the default.
        let json_without_source = serde_json::json!({
            "kind": "invoice",
            "metadata_seed": {}
        });
        let trigger: JobTrigger = serde_json::from_value(json_without_source).unwrap();
        assert_eq!(trigger.subject_source, "same");
    }

    /// A minimal VIABLE spec — one trigger flowing into one terminal.
    /// Every write path that sets a row ACTIVE runs the viability
    /// gate, so a step-less fixture would be refused (and described
    /// work no Job could ever finish, which is why the gate exists).
    fn seed_spec(kind: &str) -> WorkflowSpec {
        WorkflowSpec::platform_seed(
            kind,
            format!("Test {kind}"),
            "test",
            vec!["asset".into()],
            vec![
                StepSpec {
                    title: "start".into(),
                    kind: "task".into(),
                    ready_when: "true".into(),
                    ..Default::default()
                },
                StepSpec {
                    title: "finish".into(),
                    kind: "task".into(),
                    ready_when: "steps.start.done".into(),
                    terminal: Some(Terminal {
                        outcome: "done".into(),
                    }),
                    ..Default::default()
                },
            ],
        )
    }

    /// Shared write-path actor: every registry write records an
    /// event, and the event needs a who. Tests are exempt from the
    /// no-wallclock lint, so `Utc::now()` rides along at call sites.
    fn test_actor() -> boss_core::actor::ActorId {
        boss_core::actor::ActorId::Human("emp-test".into())
    }

    #[tokio::test]
    async fn create_draft_assigns_next_version() {
        let reg = InMemoryWorkflows::for_fixture();
        let v1 = reg
            .create_draft(seed_spec("repair"), &test_actor(), Utc::now())
            .await
            .unwrap();
        assert_eq!(v1.version, 1);
        assert_eq!(v1.status, WorkflowStatus::Draft);

        let v2 = reg
            .create_draft(seed_spec("repair"), &test_actor(), Utc::now())
            .await
            .unwrap();
        assert_eq!(v2.version, 2);
        assert_eq!(v2.status, WorkflowStatus::Draft);
    }

    #[tokio::test]
    async fn publish_promotes_draft_and_retires_previous_active() {
        let reg = InMemoryWorkflows::for_fixture();

        // v1 drafted and published.
        reg.create_draft(seed_spec("repair"), &test_actor(), Utc::now())
            .await
            .unwrap();
        let active_v1 = reg
            .publish("repair", &test_actor(), Utc::now())
            .await
            .unwrap();
        assert_eq!(active_v1.version, 1);
        assert_eq!(active_v1.status, WorkflowStatus::Active);

        // v2 drafted and published.
        reg.create_draft(seed_spec("repair"), &test_actor(), Utc::now())
            .await
            .unwrap();
        let active_v2 = reg
            .publish("repair", &test_actor(), Utc::now())
            .await
            .unwrap();
        assert_eq!(active_v2.version, 2);
        assert_eq!(active_v2.status, WorkflowStatus::Active);

        // v1 now retired; only v2 is active.
        let v1 = reg.get_version("repair", 1).await.unwrap();
        assert_eq!(v1.status, WorkflowStatus::Retired);
        let current = reg.get_active("repair").await.unwrap();
        assert_eq!(current.version, 2);
    }

    fn return_contract_workflow(version: u32, extra_outcome: &str) -> WorkflowSpec {
        let mut spec = seed_spec("station-return-test");
        spec.metadata = serde_json::json!({
            "returns": {
                "version": version,
                "outcomes": [{ "outcome": "done" }, { "outcome": extra_outcome }]
            }
        });
        spec
    }

    #[tokio::test]
    async fn station_return_publish_keeps_same_interface_and_refuses_an_unversioned_change() {
        let registry = InMemoryWorkflows::for_fixture();
        let actor = test_actor();
        let mut spec = return_contract_workflow(1, "held");
        registry
            .create_draft(seed_spec(&spec.kind), &actor, Utc::now())
            .await
            .unwrap();
        registry
            .publish(&spec.kind, &actor, Utc::now())
            .await
            .unwrap();
        registry
            .create_draft(spec.clone(), &actor, Utc::now())
            .await
            .unwrap();
        registry
            .publish(&spec.kind, &actor, Utc::now())
            .await
            .unwrap();

        spec.metadata["returns"]["outcomes"]
            .as_array_mut()
            .unwrap()
            .reverse();
        registry
            .create_draft(spec.clone(), &actor, Utc::now())
            .await
            .unwrap();
        let current = registry
            .publish(&spec.kind, &actor, Utc::now())
            .await
            .unwrap();
        assert_eq!(current.version, 3);

        let changed = return_contract_workflow(1, "refused");
        let draft = registry
            .create_draft(changed, &actor, Utc::now())
            .await
            .unwrap();
        let events_before = registry.recorded_events().len();
        let refusal = registry
            .publish(&spec.kind, &actor, Utc::now())
            .await
            .unwrap_err();
        assert!(
            matches!(refusal, WorkflowError::Conflict(why) if why.contains("requires a return contract version greater than 1"))
        );
        assert_eq!(registry.get_active(&spec.kind).await.unwrap(), current);
        assert_eq!(
            registry
                .get_version(&spec.kind, draft.version)
                .await
                .unwrap(),
            draft
        );
        assert_eq!(registry.recorded_events().len(), events_before);
    }

    #[tokio::test]
    async fn station_return_publish_authored_keeps_the_retired_contract_until_parent_accepts() {
        use crate::station_queue::StationPredicate;
        use crate::stations::{InMemoryStations, StationKind, StationMode, StationSpec};

        let stations = Arc::new(InMemoryStations::new());
        let mut child = StationSpec::draft(
            "return-station",
            "Return station",
            StationKind::Group,
            StationPredicate::default(),
            Utc::now(),
        );
        child.status = WorkflowStatus::Active;
        child.id = Some("return-station".into());
        child.parent = Some("parent-station".into());
        child.mode = Some(StationMode::Standing);
        child.admits_with = Some("station-return-test".into());
        let registry = InMemoryWorkflows::for_fixture().with_stations(stations.clone());
        let actor = test_actor();
        let spec = return_contract_workflow(1, "held");
        registry
            .publish_authored(spec.clone(), JobId::new(), &actor, Utc::now())
            .await
            .unwrap();
        stations.seed(child.clone()).unwrap();
        registry
            .retire(&spec.kind, &actor, Utc::now())
            .await
            .unwrap();
        let events_before = registry.recorded_events().len();

        let bumped = return_contract_workflow(2, "refused");
        let refusal = registry
            .publish_authored(bumped, JobId::new(), &actor, Utc::now())
            .await
            .unwrap_err();
        assert!(
            matches!(refusal, WorkflowError::Conflict(why) if why.contains("parent-station") && why.contains("accept"))
        );
        child.name = "second-return-station".into();
        child.id = Some("second-return-station".into());
        child.parent = Some("second-parent".into());
        stations.seed(child).unwrap();
        let refusal = registry
            .publish_authored(
                return_contract_workflow(2, "refused"),
                JobId::new(),
                &actor,
                Utc::now(),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(&refusal, WorkflowError::Conflict(why)
                if why.contains("`parent-station`") && why.contains("`second-parent`")),
            "every parent that has not accepted is named: {refusal}"
        );
        let legacy = seed_spec(&spec.kind);
        let refusal = registry
            .publish_authored(legacy, JobId::new(), &actor, Utc::now())
            .await
            .unwrap_err();
        assert!(
            matches!(refusal, WorkflowError::Conflict(why) if why.contains("cannot remove the published return contract"))
        );
        assert!(registry.get_active(&spec.kind).await.is_err());
        assert_eq!(
            registry.get_version(&spec.kind, 1).await.unwrap().status,
            WorkflowStatus::Retired
        );
        assert_eq!(registry.recorded_events().len(), events_before);
    }

    /// Backlog d2dd1fe0: a station that declares no protocol uses the
    /// default, so its parent answers for a changed default contract. It
    /// was counted for no parent, and the change was refused for want of
    /// one, whatever any parent routed. Its FIRST contract is judged by
    /// the same parents, at each of the three publication doors (backlog
    /// a1c64196): this adapter can read no live routes, so it refuses.
    #[tokio::test]
    async fn a_changed_default_contract_waits_for_the_parents_of_its_users() {
        use crate::station_queue::StationPredicate;
        use crate::stations::{InMemoryStations, StationKind, StationMode, StationSpec};

        let stations = Arc::new(InMemoryStations::new());
        let registry = InMemoryWorkflows::for_fixture().with_stations(stations.clone());
        let actor = test_actor();
        let default = |version, outcome| {
            let mut spec = return_contract_workflow(version, outcome);
            spec.kind = crate::station_frames::DEFAULT_ADMISSION_WORKFLOW.into();
            spec
        };
        let publish = |spec| registry.publish_authored(spec, JobId::new(), &actor, Utc::now());
        publish(default(1, "held")).await.unwrap();

        for (name, parent) in [("one", "first"), ("two", "second")] {
            let mut row = StationSpec::draft(
                name,
                name,
                StationKind::Group,
                StationPredicate::default(),
                Utc::now(),
            );
            row.status = WorkflowStatus::Active;
            row.id = Some(name.into());
            row.parent = Some(parent.into());
            row.mode = Some(StationMode::Standing);
            stations.seed(row).unwrap();
        }

        let mut relabelled = default(1, "held");
        relabelled.label = "Default admission, reworded".into();
        assert_eq!(publish(relabelled).await.unwrap().version, 2);

        let refusal = publish(default(2, "refused")).await.unwrap_err();
        assert!(
            matches!(&refusal, WorkflowError::Conflict(why)
                if why.contains("`first`") && why.contains("`second`")),
            "{refusal}"
        );

        for door in ["draft", "authored", "if-absent"] {
            let empty = InMemoryWorkflows::for_fixture().with_stations(stations.clone());
            let (first, now) = (default(1, "held"), Utc::now());
            let judged = match door {
                "draft" => {
                    let kind = first.kind.clone();
                    empty.create_draft(first, &actor, now).await.unwrap();
                    empty.publish(&kind, &actor, now).await
                }
                "authored" => {
                    empty
                        .publish_authored(first, JobId::new(), &actor, now)
                        .await
                }
                _ => {
                    empty
                        .publish_authored_if_absent(first, JobId::new(), &actor, now)
                        .await
                }
            };
            assert!(
                matches!(&judged, Err(WorkflowError::Conflict(why))
                    if why.contains("`first`") && why.contains("`second`")),
                "{door}: {judged:?}"
            );
            assert!(empty.list_active(None).await.unwrap().is_empty(), "{door}");
        }
    }

    /// Backlog 6f709551: which protocol a station admits with has one
    /// answer. The frame it admits, the routes its parent owes it and the
    /// roster a changed contract is judged against give it alike.
    #[test]
    fn the_frame_the_routes_and_the_roster_agree_on_what_a_station_admits_with() {
        use crate::station_queue::StationPredicate;
        use crate::stations::{StationKind, StationMode, StationSpec};

        const DEFAULT: &str = crate::station_frames::DEFAULT_ADMISSION_WORKFLOW;
        const OWN: &str = "own";
        let protocol = |kind: &str| {
            let step = StepSpec {
                title: "work".into(),
                kind: "task".into(),
                ready_when: "true".into(),
                ..Default::default()
            };
            let mut spec =
                WorkflowSpec::platform_seed(kind, kind, "test", vec!["custom".into()], vec![step]);
            spec.metadata = serde_json::json!({
                "owner": "child",
                "returns": {"version": 1, "outcomes": [{"outcome": format!("{kind}-outcome")}]}
            });
            spec
        };
        let workflows = [protocol(OWN), protocol(DEFAULT)];
        let row = |id: &str| {
            let mut row = StationSpec::draft(
                id,
                id,
                StationKind::Group,
                StationPredicate::default(),
                Utc::now(),
            );
            row.status = WorkflowStatus::Active;
            row.id = Some(id.into());
            row.mode = Some(StationMode::Standing);
            row
        };
        let job = boss_core::job::Job {
            status: boss_core::job::JobStatus::Open,
            ..boss_core::job::Job::new(
                "a-packet",
                boss_core::job::Subject::new("custom", "agree"),
                "Agree",
                "emp-test",
                boss_core::job::Priority::Standard,
                Utc::now().date_naive(),
            )
        };

        let standing = Some(StationMode::Standing);
        for (why, mode, id, admits_with, expected) in [
            ("its own", standing, Some("child"), Some(OWN), Some(OWN)),
            ("standing", standing, Some("child"), None, Some(DEFAULT)),
            (
                "ad-hoc",
                Some(StationMode::AdHoc),
                Some("child"),
                None,
                None,
            ),
            ("no mode", None, Some("child"), None, None),
            ("no id", standing, None, None, None),
            ("blank id", standing, Some(" "), None, None),
        ] {
            let mut child = row("child");
            child.parent = Some("parent".into());
            child.mode = mode;
            child.id = id.map(str::to_owned);
            child.admits_with = admits_with.map(str::to_owned);

            let live = workflows
                .iter()
                .find(|spec| spec.kind == admits_with.unwrap_or(DEFAULT));
            let frame = crate::station_frames::plan_admission(
                &child,
                live,
                &job,
                &[],
                Utc::now(),
                boss_core::job::StepId::new,
            )
            .unwrap_or_else(|refused| panic!("{why}: {refused}"));
            assert_eq!(
                frame.map(|plan| plan.frame.workflow_kind).as_deref(),
                expected,
                "the frame of {why}"
            );

            let none: crate::station_routes::StationRouteSet =
                serde_json::from_value(serde_json::json!({
                    "parent": "parent", "version": 1, "rules": []
                }))
                .unwrap();
            let owed = none.validate(&[row("parent"), child.clone()], &workflows);
            match expected {
                None => assert_eq!(owed, Ok(()), "the routes of {why}"),
                Some(kind) => assert!(
                    matches!(&owed, Err(said) if said.contains(&format!("`{kind}-outcome`"))),
                    "the routes of {why}: {owed:?}"
                ),
            }

            let roster = StationRoster::Rows(vec![child]);
            let listed: Vec<_> = [OWN, DEFAULT]
                .into_iter()
                .filter(|kind| !roster.admitting_rows(kind).is_empty())
                .collect();
            assert_eq!(listed, Vec::from_iter(expected), "the roster of {why}");
        }
    }

    /// Backlog 57be6bf1: a roster that LISTS the default's users, every
    /// one top-level, has no parent to ask. A roster that was not read,
    /// or that lists no user, answers the same empty set of parents and
    /// stays refused: silence is not acceptance. So does a top-level
    /// user's own route set that was not read, and a protocol a station
    /// names itself.
    #[test]
    fn only_a_roster_that_lists_top_level_users_excuses_the_default_from_a_parent() {
        use crate::station_queue::StationPredicate;
        use crate::stations::{StationKind, StationMode, StationSpec};

        let default = crate::station_frames::DEFAULT_ADMISSION_WORKFLOW;
        let row = |admits_with: Option<&str>| {
            let mut row = StationSpec::draft(
                "root",
                "root",
                StationKind::Group,
                StationPredicate::default(),
                Utc::now(),
            );
            row.status = WorkflowStatus::Active;
            row.id = Some("root".into());
            row.mode = Some(StationMode::Standing);
            row.admits_with = admits_with.map(str::to_owned);
            row
        };
        let raise = |roster: StationRoster, kind: &str, routes: &ParentRoutes| {
            let of = |version, outcome| {
                let mut spec = return_contract_workflow(version, outcome);
                spec.kind = kind.into();
                spec
            };
            let live = [of(1, "held")];
            roster.gate_return_transition(&live, &live, &of(2, "refused"), routes)
        };
        let read = ParentRoutes::from([("root".to_owned(), Ok(None))]);

        // A first contract asks each listed parent that has live routes
        // (a1c64196). One with none is recorded and not asked, for a
        // station's own protocol too, and with no parent listed there is
        // none to ask. What could not be read is refused.
        let mut first = return_contract_workflow(1, "held");
        first.kind = "own".into();
        let child = || {
            let mut child = row(Some("own"));
            (child.name, child.id) = ("child".into(), Some("child".into()));
            child.parent = Some("root".into());
            vec![child]
        };
        let of = |root: Result<Option<LiveRoutes>, String>| {
            ParentRoutes::from([("root".to_owned(), root), ("child".to_owned(), Ok(None))])
        };
        for (why, roster, routes, accepted) in [
            (
                "roster unread",
                StationRoster::Unavailable("dark".into()),
                of(Ok(None)),
                None,
            ),
            ("unjudged", StationRoster::Unjudged, of(Ok(None)), Some(0)),
            (
                "top-level",
                StationRoster::Rows(vec![row(Some("own"))]),
                of(Ok(None)),
                Some(0),
            ),
            (
                "a parent with no routes",
                StationRoster::Rows(child()),
                of(Ok(None)),
                Some(1),
            ),
            (
                "a parent whose routes could not be read",
                StationRoster::Rows(child()),
                of(Err("dark".into())),
                None,
            ),
        ] {
            let judged = roster.gate_return_transition(&[], &[], &first, &routes);
            let asked = judged.as_ref().ok().map(Vec::len);
            assert_eq!(asked, accepted, "{why}: {judged:?}");
        }

        let accepted = raise(StationRoster::Rows(vec![row(None)]), default, &read);
        assert_eq!(accepted.unwrap(), Vec::new());

        for (why, roster, kind, routes) in [
            ("unjudged", StationRoster::Unjudged, default, &read),
            (
                "unread",
                StationRoster::Unavailable("dark".into()),
                default,
                &read,
            ),
            ("empty", StationRoster::Rows(vec![]), default, &read),
            (
                "no user",
                StationRoster::Rows(vec![row(Some("own"))]),
                default,
                &read,
            ),
            (
                "own protocol",
                StationRoster::Rows(vec![row(Some("own"))]),
                "own",
                &read,
            ),
            (
                "routes unread",
                StationRoster::Rows(vec![row(None)]),
                default,
                &ParentRoutes::new(),
            ),
        ] {
            assert!(
                matches!(raise(roster, kind, routes), Err(WorkflowError::Conflict(_))),
                "{why} was accepted"
            );
        }
    }

    #[tokio::test]
    async fn retire_flips_active_to_retired() {
        let reg = InMemoryWorkflows::for_fixture();
        reg.create_draft(seed_spec("repair"), &test_actor(), Utc::now())
            .await
            .unwrap();
        reg.publish("repair", &test_actor(), Utc::now())
            .await
            .unwrap();

        reg.retire("repair", &test_actor(), Utc::now())
            .await
            .unwrap();
        let err = reg.get_active("repair").await.unwrap_err();
        match err {
            WorkflowError::NotFound(_) => {}
            other => panic!("expected NotFound, got {other:?}"),
        }
    }

    /// ebd7bb70: the publish guard's "resolve that draft first" now has
    /// a resolution. A draft admitted nothing and may be removed; the
    /// removal goes on the record; history refuses; a typo is NotFound.
    #[tokio::test]
    async fn a_draft_can_be_discarded_and_history_cannot() {
        let reg = InMemoryWorkflows::for_fixture();
        let d = reg
            .create_draft(seed_spec("repair"), &test_actor(), Utc::now())
            .await
            .unwrap();
        reg.discard_draft("repair", d.version, &test_actor(), Utc::now())
            .await
            .unwrap();
        // Gone: publishing now finds no draft.
        match reg.publish("repair", &test_actor(), Utc::now()).await {
            Err(WorkflowError::NotFound(_)) => {}
            other => panic!("draft should be gone, got {other:?}"),
        }
        // The discard is on the record.
        assert!(
            reg.recorded_events()
                .iter()
                .any(|e| e.kind == crate::events::WORKFLOW_DRAFT_DISCARDED),
            "discard must record jobs.kind.draft_discarded"
        );
        // History refuses: publish a fresh draft, then try to discard it.
        let d2 = reg
            .create_draft(seed_spec("repair"), &test_actor(), Utc::now())
            .await
            .unwrap();
        reg.publish("repair", &test_actor(), Utc::now())
            .await
            .unwrap();
        match reg
            .discard_draft("repair", d2.version, &test_actor(), Utc::now())
            .await
        {
            Err(WorkflowError::Conflict(m)) => assert!(m.contains("history"), "{m}"),
            other => panic!("active must refuse discard, got {other:?}"),
        }
        // A version that never existed is NotFound, not a silent success.
        match reg
            .discard_draft("repair", 99, &test_actor(), Utc::now())
            .await
        {
            Err(WorkflowError::NotFound(_)) => {}
            other => panic!("expected NotFound, got {other:?}"),
        }
    }

    /// ce8b7d66: a (kind, version) pair names ONE protocol forever. The
    /// allocator took MAX(version)+1 over the rows that exist, so
    /// discarding the newest draft freed its number and the next draft
    /// took it — and every packet already pinned to that pair (an
    /// experiment admits to a draft, `boss job convert --to vN` moves
    /// one onto it) silently ran the new text. A discarded number stays
    /// spent, on every allocation path.
    #[tokio::test]
    async fn a_discarded_version_number_is_never_reused() {
        let reg = InMemoryWorkflows::for_fixture();
        let v1 = reg
            .create_draft(seed_spec("repair"), &test_actor(), Utc::now())
            .await
            .unwrap();
        reg.discard_draft("repair", v1.version, &test_actor(), Utc::now())
            .await
            .unwrap();
        let next = reg
            .create_draft(seed_spec("repair"), &test_actor(), Utc::now())
            .await
            .unwrap();
        assert_eq!(
            next.version, 2,
            "v1 was discarded, so the next draft must be v2, never v1 again"
        );

        // The authored-publish path allocates too, and must skip it as well.
        reg.discard_draft("repair", next.version, &test_actor(), Utc::now())
            .await
            .unwrap();
        let authored = reg
            .publish_authored(seed_spec("repair"), JobId::new(), &test_actor(), Utc::now())
            .await
            .unwrap();
        assert_eq!(authored.version, 3, "v1 and v2 are spent; the next is v3");
    }

    /// BY DECISION (backlog ce8b7d66): `get_version` serves a DRAFT row,
    /// because experiment admission reads its `candidate_version` here
    /// and a candidate is a draft until a promote publishes it. The
    /// guard is at the doors that pin — a split onto an unpublished
    /// version takes Publish on `workflow`, and `boss job convert`
    /// refuses a draft target — each pinned by its own test.
    #[tokio::test]
    async fn get_version_serves_a_draft() {
        let reg = InMemoryWorkflows::for_fixture();
        let d = reg
            .create_draft(seed_spec("repair"), &test_actor(), Utc::now())
            .await
            .unwrap();
        let served = reg.get_version("repair", d.version).await.unwrap();
        assert_eq!(served.status, WorkflowStatus::Draft);
    }

    #[tokio::test]
    async fn retire_is_idempotent() {
        let reg = InMemoryWorkflows::for_fixture();
        // Retiring a kind with no active row is a no-op, not an error.
        reg.retire("never-existed", &test_actor(), Utc::now())
            .await
            .unwrap();
        reg.retire("never-existed", &test_actor(), Utc::now())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn publish_without_draft_returns_not_found() {
        let reg = InMemoryWorkflows::for_fixture();
        let err = reg
            .publish("repair", &test_actor(), Utc::now())
            .await
            .unwrap_err();
        match err {
            WorkflowError::NotFound(_) => {}
            other => panic!("expected NotFound, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn list_active_filters_by_category() {
        let reg = InMemoryWorkflows::for_fixture();
        let mut refurb = seed_spec("refurb");
        refurb.category = "refurb".into();
        reg.seed(WorkflowSpec {
            status: WorkflowStatus::Active,
            ..refurb
        })
        .unwrap();

        let mut sale = seed_spec("sale");
        sale.category = "sales".into();
        reg.seed(WorkflowSpec {
            status: WorkflowStatus::Active,
            ..sale
        })
        .unwrap();

        let all = reg.list_active(None).await.unwrap();
        assert_eq!(all.len(), 2);

        let sales_only = reg.list_active(Some("sales")).await.unwrap();
        assert_eq!(sales_only.len(), 1);
        assert_eq!(sales_only[0].kind, "sale");
    }

    #[test]
    fn materialize_expands_title_template_and_sets_blocked_by() {
        // v2: the DAG is implicit in `ready_when`. `intake` is the
        // trigger; `diagnosis` + `parts-pull` both depend on it
        // (recovered into `blocked_by` from their predicates) and are
        // terminals so the spec is viable.
        let spec = WorkflowSpec::platform_seed(
            "repair",
            "Repair",
            "service",
            vec!["asset".into()],
            vec![
                StepSpec {
                    title: "intake".into(),
                    kind: "intake".into(),
                    ready_when: "true".into(),
                    title_template: "Intake {subject.id}".into(),
                    ..Default::default()
                },
                StepSpec {
                    title: "diagnosis".into(),
                    kind: "diagnosis".into(),
                    ready_when: "steps.intake.done".into(),
                    title_template: "Diagnose".into(),
                    terminal: Some(Terminal {
                        outcome: "diagnosed".into(),
                    }),
                    ..Default::default()
                },
                StepSpec {
                    title: "parts-pull".into(),
                    kind: "parts-pull".into(),
                    ready_when: "steps.intake.done".into(),
                    title_template: "Parts check".into(),
                    terminal: Some(Terminal {
                        outcome: "pulled".into(),
                    }),
                    ..Default::default()
                },
            ],
        );

        let subject = Subject::new("asset", "SYS-42");
        let job_id = JobId::new();
        let job_metadata = serde_json::Value::Object(Default::default());

        let mut counter = 0u32;
        let steps = materialize_steps(&spec, &subject, job_id, &job_metadata, || {
            counter += 1;
            let raw = Uuid::from_u128(counter as u128);
            StepId::from_uuid(raw)
        });

        assert_eq!(steps.len(), 3);

        // Trigger intake: title expanded, no deps, Ready at open.
        assert_eq!(steps[0].kind, "intake");
        assert_eq!(steps[0].title, "Intake SYS-42");
        assert!(steps[0].blocked_by.is_empty());
        assert_eq!(steps[0].status, StepStatus::Ready);

        // Dependents: both blocked_by the trigger step, Pending at open.
        assert_eq!(steps[1].kind, "diagnosis");
        assert_eq!(steps[1].blocked_by, vec![steps[0].id]);
        assert_eq!(steps[1].status, StepStatus::Pending);
        assert_eq!(steps[2].kind, "parts-pull");
        assert_eq!(steps[2].blocked_by, vec![steps[0].id]);

        // job_id threaded through.
        for s in &steps {
            assert_eq!(s.job_id, job_id);
        }
    }

    /// The feedback flow collects exactly one thing per DECIDING step
    /// — a disposition — so every step must close on its own defaults
    /// plus that.
    ///
    /// There are two deciding steps since v10: triage routes on what
    /// the report says, and `investigate` re-routes on what the
    /// investigation found. Both are human-gated `task` steps whose
    /// declared fields the generic step surface renders, so both are
    /// collectable. A required field on any OTHER step would not be.
    ///
    /// Both halves matter. A required field anywhere else is a step
    /// nothing in this flow can satisfy, because no surface asks for
    /// it: the chrome control posts a message and the board sends a
    /// status flip. And triage must genuinely require the disposition,
    /// or routing becomes optional and the fork decorative.
    ///
    /// Regression this came from: triage shipped as `acknowledgment`,
    /// which requires `document_title`. Validators run at `completed`,
    /// so the Job materialized cleanly and looked healthy in the
    /// The `user-feedback` protocol, read from the bundle it now lives
    /// in (e332a320). These tests used to call a Rust `user_feedback_spec()`;
    /// reading the bundle is strictly stronger, because the bundle is
    /// what a deployment actually seeds — a test against the Rust copy
    /// could pass while the shipped protocol differed.
    fn user_feedback_spec() -> WorkflowSpec {
        crate::seed_loader::load_workflows(platform_bundle_path())
            .expect("the platform Workflow bundle parses")
            .into_iter()
            .find(|w| w.kind == "user-feedback")
            .expect("the bundle carries user-feedback")
    }

    /// waiting column; the only symptom was a 400 the first time a
    /// human tried to triage real feedback.
    #[test]
    fn user_feedback_collects_only_the_triage_disposition() {
        let spec = user_feedback_spec();
        let registry = crate::step_registry::StepRegistry::v1();
        let subject = Subject::new("custom", "/system");
        let job_metadata = serde_json::Value::Object(Default::default());
        let mut i = 0u32;
        let steps = materialize_steps(&spec, &subject, JobId::new(), &job_metadata, || {
            i += 1;
            StepId::from_uuid(Uuid::from_u128(i as u128))
        });
        assert!(!steps.is_empty(), "user-feedback materialized no steps");

        let mut operator_supplied: Vec<String> = Vec::new();

        for s in &steps {
            let mut metadata = s.metadata.clone();

            // Stand in for what the operator types. A pipe-shaped
            // field_type is an enum, so the first value is a legal
            // answer; anything else required here would be a field no
            // surface in this flow collects.
            for f in s.fields.iter().filter(|f| f.required) {
                operator_supplied.push(format!("{}.{}", s.title, f.name));
                let sample = f.field_type.split('|').next().unwrap_or("x");
                if let serde_json::Value::Object(m) = &mut metadata {
                    m.insert(
                        f.name.clone(),
                        serde_json::Value::String(sample.to_string()),
                    );
                }
            }
            // …and what the KIND's own surface collects. A StepType's
            // required fields are the kind's completion contract, and
            // the kind's surface (plugin or platform) is what asks for
            // them — v11's `answer-question` design-review collects
            // verdict + answer through its own form, exactly like the
            // approval Workflow's decide step. Only spec-declared
            // fields were simulated before, which made any kind with
            // its own required fields read as "can never complete".
            if let Some(st) = registry.get(&s.kind) {
                for f in st.fields.iter().filter(|f| f.required) {
                    let sample = f.field_type.split('|').next().unwrap_or("x");
                    if let serde_json::Value::Object(m) = &mut metadata
                        && !m.contains_key(f.name)
                    {
                        m.insert(
                            f.name.to_string(),
                            serde_json::Value::String(sample.to_string()),
                        );
                    }
                }
            }

            let result = registry
                .validate_metadata(&s.kind, &metadata)
                .and_then(|()| {
                    crate::step_registry::StepRegistry::validate_authored_fields(
                        &s.fields, &metadata,
                    )
                });
            if let Err(errors) = result {
                panic!(
                    "step `{}` (kind `{}`) can never be completed as materialized — {}",
                    s.title,
                    s.kind,
                    errors
                        .iter()
                        .map(|e| e.to_string())
                        .collect::<Vec<_>>()
                        .join("; ")
                );
            }
        }

        assert_eq!(
            operator_supplied,
            vec![
                "Triage feedback.disposition".to_string(),
                "Reproduce and investigate.disposition".to_string(),
                "Draft the design.design_id".to_string(),
                "Decide the design.verdict".to_string(),
                // Declared since backlog a14f04b3: the answer-question
                // kind always required it and its surface collects it.
                "Decide the design.answer".to_string(),
            ],
            "the feedback flow collects a disposition at each deciding step, the id of \
             the design the draft filed (`boss design --answers` writes it, f90ca046), \
             and a verdict and answer at the design review, nothing else; anything else \
             here is a step no surface can complete"
        );
    }

    /// The routing table triage actually implements. A shipped change
    /// answers a feedback packet by completing the step its
    /// disposition opened, so "which step did `build` open" has to be
    /// an answerable question rather than something a caller guesses
    /// from the label.
    #[test]
    fn each_disposition_names_the_branch_it_opened() {
        for (disposition, slug, terminal) in [
            ("reproduce", "investigate", false),
            // The route opens the executor's draft; the founder's
            // design-review waits on it (f90ca046).
            ("design", "draft-design", false),
            ("build", "build", false),
            ("needs-info", "needs-info", false),
            ("duplicate", "duplicate", true),
            ("decline", "declined", true),
        ] {
            let branch = feedback_branch_for_disposition(disposition)
                .unwrap_or_else(|| panic!("`{disposition}` opens no branch"));
            assert_eq!(
                branch.slug, slug,
                "`{disposition}` routed to the wrong step"
            );
            assert_eq!(
                branch.terminal, terminal,
                "`{disposition}` disagrees about whether its branch ends the Job"
            );
        }
    }

    /// EVERY value of the disposition enum resolves — the same
    /// property the viability lint proves about successors, asserted
    /// against the lookup callers use. A disposition with no branch
    /// here is an item that routes nowhere.
    #[test]
    fn every_declared_disposition_resolves_to_a_branch() {
        let spec = user_feedback_spec();
        let triage = spec
            .steps
            .iter()
            .find(|s| s.title == "triage")
            .expect("triage step present");
        let field = triage
            .fields
            .iter()
            .find(|f| f.name == "disposition")
            .expect("triage collects a disposition");
        for value in field.field_type.split('|') {
            assert!(
                feedback_branch_for_disposition(value).is_some(),
                "disposition `{value}` is offered to triagers but opens no branch"
            );
        }
    }

    /// An unknown disposition is `None`, not a wrong answer. A caller
    /// completing "whatever branch this opened" must be able to tell
    /// "nothing" from "something".
    #[test]
    fn an_unknown_disposition_opens_no_branch() {
        assert_eq!(feedback_branch_for_disposition("wontfix"), None);
        assert_eq!(feedback_branch_for_disposition(""), None);
    }

    #[test]
    fn materialize_surfaces_claimable_and_leaves_authority_intact() {
        // The dispatcher reads the materialized STEP, never the spec —
        // it reacts to an event with no workflow row in hand. So
        // `claimable` has to ride into step metadata the same way
        // `authority_role` does, or the flag is invisible where it is
        // consulted.
        //
        // The second assertion is the one that matters for security:
        // making a step claimable must not disturb its authority.
        // Claimability decides who the packet WAITS for; authority
        // decides who may act. Widening the first while silently
        // clearing the second would turn a queue into an open door.
        let spec = WorkflowSpec::platform_seed(
            "review",
            "Review",
            "governance",
            vec!["custom".into()],
            vec![StepSpec {
                title: "decide".into(),
                kind: "sign-off".into(),
                ready_when: "true".into(),
                authority_role: Some("platform-admin".into()),
                claimable: Some(true),
                terminal: Some(Terminal {
                    outcome: "decided".into(),
                }),
                ..Default::default()
            }],
        );
        let subject = Subject::new("custom", "docs/design/x.md");
        let job_metadata = serde_json::Value::Object(Default::default());
        let mut i = 0u32;
        let steps = materialize_steps(&spec, &subject, JobId::new(), &job_metadata, || {
            i += 1;
            StepId::from_uuid(Uuid::from_u128(i as u128))
        });
        let md = &steps[0].metadata;
        assert_eq!(
            md.get("claimable").and_then(|v| v.as_bool()),
            Some(true),
            "the dispatcher cannot honour a flag it cannot see"
        );
        assert_eq!(
            md.get("authority_role").and_then(|v| v.as_str()),
            Some("platform-admin"),
            "claimable must not disturb authority — a role queue is \
             still gated on the role"
        );
    }

    #[test]
    fn a_step_says_nothing_about_claimability_by_default() {
        // Absent means today's behaviour. Every existing Workflow row
        // deserialises with `claimable: None` and must materialize
        // exactly as it does now, or this change silently unassigns
        // the whole system.
        let spec = WorkflowSpec::platform_seed(
            "review",
            "Review",
            "governance",
            vec!["custom".into()],
            vec![StepSpec {
                title: "decide".into(),
                kind: "sign-off".into(),
                ready_when: "true".into(),
                authority_role: Some("platform-admin".into()),
                terminal: Some(Terminal {
                    outcome: "decided".into(),
                }),
                ..Default::default()
            }],
        );
        let subject = Subject::new("custom", "x");
        let job_metadata = serde_json::Value::Object(Default::default());
        let mut i = 0u32;
        let steps = materialize_steps(&spec, &subject, JobId::new(), &job_metadata, || {
            i += 1;
            StepId::from_uuid(Uuid::from_u128(i as u128))
        });
        assert!(
            steps[0].metadata.get("claimable").is_none(),
            "an unset flag must not appear in step metadata at all — the \
             dispatcher defaults it to false, and writing it explicitly \
             would make every step look deliberately non-claimable"
        );
    }

    #[test]
    fn materialize_surfaces_authority_role_into_metadata() {
        // Single-step Workflow: the one step is both the trigger and
        // the terminal (viable). authority_role must be surfaced into
        // step metadata so the sign-off gate can enforce it.
        let spec = WorkflowSpec::platform_seed(
            "cert",
            "Certification",
            "service",
            vec!["asset".into()],
            vec![StepSpec {
                title: "annual".into(),
                kind: "sign-off".into(),
                ready_when: "true".into(),
                title_template: "Annual".into(),
                sign_offs_required: vec!["platform-admin".into()],
                assurance_required: None,
                authority_role: Some("qa-lead".into()),
                terminal: Some(Terminal {
                    outcome: "certified".into(),
                }),
                ..Default::default()
            }],
        );
        let subject = Subject::new("asset", "SYS-1");
        let job_metadata = serde_json::Value::Object(Default::default());
        let mut i = 0u32;
        let steps = materialize_steps(&spec, &subject, JobId::new(), &job_metadata, || {
            i += 1;
            StepId::from_uuid(Uuid::from_u128(i as u128))
        });
        assert_eq!(
            steps[0]
                .metadata
                .get("authority_role")
                .and_then(|v| v.as_str()),
            Some("qa-lead"),
            "authority_role must land in step metadata so the sign-off gate picks it up"
        );
        assert_eq!(
            steps[0].sign_offs_required,
            vec!["platform-admin".to_string()]
        );
    }

    /// One declaration, three keys written (f5ebd2e1 car 1, 67a58840).
    /// The spec below declares ONLY an audience on each step — no
    /// `authority_role`, no assignee — and the materialised packet
    /// carries exactly the keys today's readers already look for:
    /// `assignee_id` for an individual, `metadata.authority_role` for a
    /// role, `metadata.station` for a station, and the audience itself
    /// so a later reader can check the projection against its source.
    fn one_step_with(title: &str, audience: crate::audience::Audience) -> StepSpec {
        StepSpec {
            title: title.into(),
            kind: "task".into(),
            ready_when: "true".into(),
            title_template: title.into(),
            audience: Some(audience),
            terminal: Some(Terminal {
                outcome: "done".into(),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn materialize_writes_the_selectors_an_audience_derives() {
        use crate::audience::Audience;
        let spec = WorkflowSpec::platform_seed(
            "audience-probe",
            "Audience probe",
            "platform",
            vec!["custom".into()],
            vec![
                one_step_with("for-a-person", Audience::Individual("emp-david".into())),
                one_step_with("for-a-role", Audience::Role("platform-admin".into())),
                one_step_with("for-a-station", Audience::Station("design-review".into())),
            ],
        );
        let subject = Subject::new("custom", "x");
        let job_metadata = serde_json::Value::Object(Default::default());
        let steps = materialize_steps(&spec, &subject, JobId::new(), &job_metadata, StepId::new);
        let by_slug = |slug: &str| {
            steps
                .iter()
                .find(|s| s.spec_slug.as_deref() == Some(slug))
                .expect("materialised")
        };

        let person = by_slug("for-a-person");
        assert_eq!(person.assignee_id.as_deref(), Some("emp-david"));
        assert!(person.metadata.get("authority_role").is_none());

        let role = by_slug("for-a-role");
        assert_eq!(role.assignee_id, None);
        assert_eq!(
            role.metadata.get("authority_role").and_then(|v| v.as_str()),
            Some("platform-admin"),
            "the role arm of the assignment query and every q.<role>.<kind> station read \
             this key; a role audience must write it"
        );

        let station = by_slug("for-a-station");
        assert_eq!(
            station.metadata.get("station").and_then(|v| v.as_str()),
            Some("design-review")
        );
        assert!(station.metadata.get("authority_role").is_none());

        // The declaration rides the packet beside its projection.
        for (slug, want) in [
            (
                "for-a-person",
                serde_json::json!({"individual": "emp-david"}),
            ),
            ("for-a-role", serde_json::json!({"role": "platform-admin"})),
            (
                "for-a-station",
                serde_json::json!({"station": "design-review"}),
            ),
        ] {
            assert_eq!(
                by_slug(slug).metadata.get("audience"),
                Some(&want),
                "{slug}"
            );
        }
    }

    /// One block, four keys written (c87fb59b car 1, 028891cf). The
    /// spec below declares an `agent` block on one step and none on the
    /// other; the materialised packet carries exactly the four plain
    /// keys a station predicate or the claim door reads on the first,
    /// and nothing agent-shaped on the second.
    #[test]
    fn materialize_writes_the_keys_an_agent_block_projects() {
        use crate::agent_spec::{AgentSpec, Effort};
        let mut with_agent = one_step_with("build", crate::audience::Audience::Role("x".into()));
        with_agent.agent = Some(AgentSpec {
            executor_provenance: Default::default(),
            profile: "builder".into(),
            model: "opus-5[1m]".into(),
            budget_usd: 5.0,
            effort: Effort::High,
        });
        with_agent.metadata_defaults = serde_json::json!({"procedure": "Build it."});
        let without = one_step_with("review", crate::audience::Audience::Role("x".into()));
        let spec = WorkflowSpec::platform_seed(
            "agent-probe",
            "Agent probe",
            "platform",
            vec!["custom".into()],
            vec![with_agent, without],
        );
        let subject = Subject::new("custom", "x");
        let job_metadata = serde_json::Value::Object(Default::default());
        let steps = materialize_steps(&spec, &subject, JobId::new(), &job_metadata, StepId::new);
        let by_slug = |slug: &str| {
            steps
                .iter()
                .find(|s| s.spec_slug.as_deref() == Some(slug))
                .expect("materialised")
        };

        let build = by_slug("build");
        assert_eq!(build.metadata["agent_profile"], "builder");
        assert_eq!(build.metadata["agent_model"], "opus-5[1m]");
        assert_eq!(build.metadata["agent_budget_usd"], 5.0);
        assert_eq!(build.metadata["agent_effort"], "high");
        // Beside, not instead of, the defaults and the audience keys.
        assert_eq!(build.metadata["procedure"], "Build it.");
        assert_eq!(build.metadata["authority_role"], "x");

        let review = by_slug("review");
        for key in crate::agent_spec::KEYS {
            assert!(
                review.metadata.get(key).is_none(),
                "a step with no agent block writes no `{key}`"
            );
        }
    }

    /// A step that declares no audience is materialised exactly as
    /// before: no `audience` key appears, and the legacy keys come from
    /// where they always did.
    #[test]
    fn materialize_leaves_a_step_without_an_audience_untouched() {
        let mut step = one_step_with("legacy", crate::audience::Audience::Role("x".into()));
        step.audience = None;
        step.authority_role = Some("qa-lead".into());
        let spec = WorkflowSpec::platform_seed(
            "legacy-probe",
            "Legacy probe",
            "platform",
            vec!["custom".into()],
            vec![step],
        );
        let subject = Subject::new("custom", "x");
        let job_metadata = serde_json::Value::Object(Default::default());
        let steps = materialize_steps(&spec, &subject, JobId::new(), &job_metadata, StepId::new);
        assert_eq!(steps[0].assignee_id, None);
        assert!(steps[0].metadata.get("audience").is_none());
        assert!(steps[0].metadata.get("station").is_none());
        assert_eq!(
            steps[0]
                .metadata
                .get("authority_role")
                .and_then(|v| v.as_str()),
            Some("qa-lead")
        );
    }

    #[tokio::test]
    async fn list_versions_returns_oldest_first() {
        let reg = InMemoryWorkflows::for_fixture();
        reg.create_draft(seed_spec("repair"), &test_actor(), Utc::now())
            .await
            .unwrap();
        reg.publish("repair", &test_actor(), Utc::now())
            .await
            .unwrap();
        reg.create_draft(seed_spec("repair"), &test_actor(), Utc::now())
            .await
            .unwrap();
        reg.publish("repair", &test_actor(), Utc::now())
            .await
            .unwrap();
        reg.create_draft(seed_spec("repair"), &test_actor(), Utc::now())
            .await
            .unwrap();

        let versions = reg.list_versions("repair").await.unwrap();
        assert_eq!(versions.len(), 3);
        assert_eq!(versions[0].version, 1);
        assert_eq!(versions[0].status, WorkflowStatus::Retired);
        assert_eq!(versions[1].version, 2);
        assert_eq!(versions[1].status, WorkflowStatus::Active);
        assert_eq!(versions[2].version, 3);
        assert_eq!(versions[2].status, WorkflowStatus::Draft);
    }

    // ----- v2 conditional skip: predicate-driven Skipped status -----
    //
    // v1 modeled "this tier doesn't apply to this subject" by omitting
    // the tier from materialization (`skip_when` on TierSpec). v2 makes
    // every step materialize eagerly and uses `ready_when` + the
    // re-evaluator: a branch not taken becomes `Skipped` once its
    // referenced steps are all terminal. These tests pin that behavior.

    /// A fork Workflow: `decide` (trigger) routes to either `ship` or
    /// `scrap` based on `decide`'s `outcome` metadata. Both branches
    /// are terminals, so the spec is viable.
    fn fork_spec() -> WorkflowSpec {
        WorkflowSpec::platform_seed(
            "fork-job",
            "Fork Job",
            "test",
            vec!["account".into()],
            vec![
                StepSpec {
                    title: "decide".into(),
                    kind: "task".into(),
                    ready_when: "true".into(),
                    ..Default::default()
                },
                StepSpec {
                    title: "ship".into(),
                    kind: "task".into(),
                    ready_when: "steps.decide.metadata.outcome = \"approved\"".into(),
                    terminal: Some(Terminal {
                        outcome: "shipped".into(),
                    }),
                    ..Default::default()
                },
                StepSpec {
                    title: "scrap".into(),
                    kind: "task".into(),
                    ready_when: "steps.decide.metadata.outcome = \"rejected\"".into(),
                    terminal: Some(Terminal {
                        outcome: "scrapped".into(),
                    }),
                    ..Default::default()
                },
            ],
        )
    }

    #[test]
    fn eager_materialization_creates_every_step() {
        // v2: every step materializes at Job open (no tier omission).
        // The trigger is Ready; the branches are Pending (their
        // predicates can't resolve until `decide` completes).
        let spec = fork_spec();
        let subject = Subject::new("account", "a-1");
        let job_metadata = serde_json::Value::Object(Default::default());
        let steps = materialize_steps(&spec, &subject, JobId::new(), &job_metadata, StepId::new);
        assert_eq!(steps.len(), 3, "all steps materialize eagerly");
        assert_eq!(steps[0].status, StepStatus::Ready, "trigger is Ready");
        assert_eq!(steps[1].status, StepStatus::Pending, "ship awaits decide");
        assert_eq!(steps[2].status, StepStatus::Pending, "scrap awaits decide");
        // blocked_by edges recovered from the predicates: both
        // branches depend on `decide`.
        assert_eq!(steps[1].blocked_by, vec![steps[0].id]);
        assert_eq!(steps[2].blocked_by, vec![steps[0].id]);
    }

    #[test]
    fn reevaluate_skips_branch_not_taken() {
        // After `decide` completes with outcome=approved, the
        // re-evaluator promotes `ship` to Ready and, because `scrap`'s
        // predicate is now provably false (its only ref `decide` is
        // terminal), marks `scrap` Skipped.
        let spec = fork_spec();
        let subject = Subject::new("account", "a-1");
        let job_metadata = serde_json::Value::Object(Default::default());
        let mut steps =
            materialize_steps(&spec, &subject, JobId::new(), &job_metadata, StepId::new);

        // Complete `decide` with the approved outcome.
        steps[0].status = StepStatus::Completed;
        steps[0].metadata = serde_json::json!({ "outcome": "approved" });

        let changed = reevaluate(&spec, &mut steps, &subject, &job_metadata);
        // Both branches changed status (ship → Ready, scrap → Skipped).
        assert!(changed.contains(&1), "ship should change: {changed:?}");
        assert!(changed.contains(&2), "scrap should change: {changed:?}");
        assert_eq!(
            steps[1].status,
            StepStatus::Ready,
            "approved branch is Ready"
        );
        assert_eq!(
            steps[2].status,
            StepStatus::Skipped,
            "branch not taken is Skipped"
        );
    }

    #[test]
    fn reevaluate_promotes_linear_dependent_to_ready() {
        // A simple chain: trigger → work(terminal). The dependent
        // sits Pending at open, then `reevaluate` promotes it to Ready
        // once the trigger completes. Returns the promoted index.
        let spec = WorkflowSpec::platform_seed(
            "chain",
            "Chain",
            "test",
            vec!["account".into()],
            vec![
                StepSpec {
                    title: "trigger".into(),
                    kind: "task".into(),
                    ready_when: "true".into(),
                    ..Default::default()
                },
                StepSpec {
                    title: "work".into(),
                    kind: "task".into(),
                    ready_when: "steps.trigger.done".into(),
                    terminal: Some(Terminal {
                        outcome: "done".into(),
                    }),
                    ..Default::default()
                },
            ],
        );
        let subject = Subject::new("account", "a-1");
        let job_metadata = serde_json::Value::Object(Default::default());
        let mut steps =
            materialize_steps(&spec, &subject, JobId::new(), &job_metadata, StepId::new);
        assert_eq!(steps[1].status, StepStatus::Pending);
        // The dependent's blocked_by points at the trigger.
        assert_eq!(steps[1].blocked_by, vec![steps[0].id]);

        steps[0].status = StepStatus::Completed;
        let changed = reevaluate(&spec, &mut steps, &subject, &job_metadata);
        assert_eq!(changed, vec![1]);
        assert_eq!(steps[1].status, StepStatus::Ready);
    }

    fn frame_fixture() -> (
        boss_core::job::Job,
        WorkflowSpec,
        crate::station_frames::StationFrame,
        Vec<Step>,
    ) {
        use crate::station_frames::{FramePushed, StationFrame};
        use boss_core::job::{Job, Priority};

        let now = Utc::now();
        let job = Job::new(
            "parent",
            Subject::new("account", "a-1"),
            "One packet",
            "agent",
            Priority::Standard,
            now.date_naive(),
        );
        let mut spec = fork_spec();
        spec.version = 2;
        spec.status = WorkflowStatus::Retired;
        let materialize =
            || materialize_steps(&spec, &job.subject, job.id, &job.metadata, StepId::new);
        let mut other_steps = materialize();
        let mut frame_steps = materialize();
        let frame = StationFrame {
            id: Uuid::new_v4(),
            pushed_at: now,
            admitted: FramePushed {
                job_id: job.id,
                station: "build".into(),
                workflow_kind: spec.kind.clone(),
                workflow_version: spec.version,
                step_ids: frame_steps.iter().map(|step| step.id).collect(),
                packet: Default::default(),
            },
            returned: None,
            last_return: None,
        };
        other_steps[0].status = StepStatus::Completed;
        other_steps[0].metadata = serde_json::json!({ "outcome": "rejected" });
        other_steps.append(&mut frame_steps);
        (job, spec, frame, other_steps)
    }

    #[test]
    fn station_frame_readiness_uses_only_its_admitted_step_ids() {
        let (job, spec, frame, mut steps) = frame_fixture();
        assert!(
            reevaluate_station_frame(&job, &frame, &spec, &mut steps)
                .unwrap()
                .is_empty()
        );
        assert_eq!(steps[4].status, StepStatus::Pending);
        assert_eq!(steps[5].status, StepStatus::Pending);

        steps[3].status = StepStatus::Completed;
        steps[3].metadata = serde_json::json!({ "outcome": "approved" });
        // Stored packet iteration order need not match admission order.
        steps.swap(0, 4);
        let moved = reevaluate_station_frame(&job, &frame, &spec, &mut steps).unwrap();
        assert_eq!(moved, [0, 5]);
        assert_eq!(steps[0].status, StepStatus::Ready);
        assert_eq!(steps[5].status, StepStatus::Skipped);
        assert_eq!(steps[1].status, StepStatus::Pending);
        assert_eq!(steps[2].status, StepStatus::Pending);
        assert!(
            reevaluate_station_frame(&job, &frame, &spec, &mut steps)
                .unwrap()
                .is_empty()
        );
    }

    /// A packet is held by an OPEN step that says so (backlog 4d416279):
    /// a released hold is written `false`, and a finished step holds
    /// nothing.
    #[test]
    fn a_frame_reads_a_hold_only_from_an_open_step() {
        let (job, _, frame, mut steps) = frame_fixture();
        let unheld = |steps: &[Step]| frame_view(&job, &frame, steps)["unheld"] == true;
        assert!(unheld(&steps));
        steps[1].metadata = serde_json::json!({ "hold": "waits for its review" });
        assert!(!unheld(&steps));
        steps[1].status = StepStatus::Completed;
        assert!(unheld(&steps));
        steps[1].status = StepStatus::Ready;
        steps[1].metadata = serde_json::json!({ "hold": false });
        assert!(unheld(&steps));
    }

    /// A CLEARED MARKER IS NOT A RELEASE (backlog 9d7a6b57). A bare release
    /// or a metadata merge takes `hold` off a car the dock will hold again,
    /// and a frame that moved in between cannot be moved back. So a car once
    /// held for a review, or once released, is let go only by a release at
    /// the head its gate vouches for, as the dock's own judge reads it.
    #[test]
    fn a_frame_reads_a_judged_car_unheld_only_on_a_release_at_its_gated_head() {
        let (h1, h2) = ("1".repeat(40), "2".repeat(40));
        let (mut job, _, frame, mut steps) = frame_fixture();
        job.kind = crate::regions::CAR_KIND.into();
        job.metadata = serde_json::json!({ "regate_receipt": { "head": h1 } });
        steps[1].spec_slug = Some(crate::car::REVIEW_SLUG.into());
        steps[1].status = StepStatus::Ready;
        let release =
            |sha: &str| serde_json::json!({ "sha": sha, "review": "run-r", "verdict": "release" });
        let unheld = |job: &Job, steps: &mut [Step], review: serde_json::Value| {
            steps[1].metadata = review;
            frame_view(job, &frame, steps)["unheld"] == true
        };

        let mut other_verdict = release(&h1);
        other_verdict["verdict"] = "changes".into();
        let mut no_review = release(&h1);
        no_review["review"] = "".into();
        for (review, want, why) in [
            (serde_json::json!({}), true, "a car nothing ever held"),
            (
                serde_json::json!({ "hold_sha": h1 }),
                false,
                "a review hold cleared bare",
            ),
            (
                serde_json::json!({ "hold_sha": h1, "hold": null, "bare_release": {"by": "a"} }),
                false,
                "the bare release's own record is not a verdict",
            ),
            (
                serde_json::json!({ "hold_sha": h1, "release": release(&h1) }),
                true,
                "released at its gated head",
            ),
            (
                serde_json::json!({ "hold_sha": h2, "release": release(&h1) }),
                true,
                "a release the dock's replay carried leaves the held head behind",
            ),
            (
                serde_json::json!({ "hold_sha": h2, "release": release(&h2) }),
                false,
                "released at another head",
            ),
            (
                serde_json::json!({ "release": release(&h2) }),
                false,
                "a red-train hold cleared after the head moved",
            ),
            (
                serde_json::json!({ "hold_sha": h1, "release": other_verdict }),
                false,
                "a record that is no release",
            ),
            (
                serde_json::json!({ "hold_sha": h1, "release": no_review }),
                false,
                "a release that names no review",
            ),
            (
                serde_json::json!({ "release": release(&h1), "hold": "judged red" }),
                false,
                "held again after its release",
            ),
            (
                serde_json::json!({ "release": release(&h1), "operator_stop": true }),
                false,
                "stopped by an operator",
            ),
        ] {
            assert_eq!(unheld(&job, &mut steps, review), want, "{why}");
        }

        // A head nobody can read vouches for nothing.
        let released = serde_json::json!({ "hold_sha": h1, "release": release(&h1) });
        job.metadata = serde_json::json!({});
        assert!(!unheld(&job, &mut steps, released));
        assert!(unheld(&job, &mut steps, serde_json::json!({})));
    }

    /// A car whose protocol declares its own Release step waits for that
    /// step's release, whether or not anything holds it (backlog 74515a2c).
    #[test]
    fn a_frame_reads_a_phased_car_unheld_only_once_its_release_step_records_one() {
        let h1 = "1".repeat(40);
        let (mut job, _, frame, mut steps) = frame_fixture();
        job.kind = crate::regions::CAR_KIND.into();
        job.metadata = serde_json::json!({ "regate_receipt": { "head": h1 } });
        steps[1].spec_slug = Some(crate::car::REVIEW_SLUG.into());
        steps[1].status = StepStatus::Completed;
        steps[2].spec_slug = Some(crate::eligibility::RELEASE_STEP.into());
        steps[2].status = StepStatus::Ready;
        steps[2].metadata = serde_json::json!({});
        assert!(frame_view(&job, &frame, &steps)["unheld"] == false);
        steps[2].metadata = serde_json::json!({
            "hold_sha": h1,
            "release": { "sha": h1, "review": "run-r", "verdict": "release" },
        });
        assert!(frame_view(&job, &frame, &steps)["unheld"] == true);
        // The review reopened: its release is not one of a finished review.
        steps[1].status = StepStatus::Ready;
        assert!(frame_view(&job, &frame, &steps)["unheld"] == false);
    }

    #[test]
    fn station_frame_readiness_refuses_a_different_packet_workflow_or_returned_frame() {
        use crate::station_frames::{FramePopped, RecordedReturn};

        let (job, mut spec, mut frame, mut steps) = frame_fixture();
        frame.admitted.job_id = JobId::new();
        assert!(reevaluate_station_frame(&job, &frame, &spec, &mut steps).is_err());
        frame.admitted.job_id = job.id;

        spec.version += 1;
        assert!(reevaluate_station_frame(&job, &frame, &spec, &mut steps).is_err());
        spec.version -= 1;
        spec.kind = "other".into();
        assert!(reevaluate_station_frame(&job, &frame, &spec, &mut steps).is_err());
        spec.kind.clone_from(&frame.admitted.workflow_kind);

        frame.returned = Some(RecordedReturn {
            event_id: Uuid::new_v4(),
            at: frame.pushed_at,
            returned: FramePopped {
                job_id: job.id,
                frame_id: frame.id,
                terminal_step_id: steps[4].id,
                outcome: "shipped".into(),
                parent_route: None,
            },
        });
        assert!(reevaluate_station_frame(&job, &frame, &spec, &mut steps).is_err());
    }

    #[test]
    fn station_frame_readiness_refuses_uncertain_step_identity_before_changing_status() {
        let (job, spec, frame, mut steps) = frame_fixture();
        steps[3].status = StepStatus::Completed;
        steps[3].metadata = serde_json::json!({ "outcome": "approved" });
        let mut missing = steps.clone();
        missing.pop();
        let mut foreign = steps.clone();
        foreign[5].job_id = JobId::new();
        let mut slugless = steps.clone();
        slugless[5].spec_slug = None;
        let mut duplicate = steps.clone();
        duplicate.push(steps[5].clone());
        for rows in [&mut missing, &mut foreign, &mut slugless, &mut duplicate] {
            assert!(reevaluate_station_frame(&job, &frame, &spec, rows).is_err());
            assert_eq!(rows[4].status, StepStatus::Pending);
        }
        let mut malformed_frame = frame;
        malformed_frame.admitted.step_ids[2] = malformed_frame.admitted.step_ids[1];
        assert!(reevaluate_station_frame(&job, &malformed_frame, &spec, &mut steps).is_err());
        assert_eq!(steps[4].status, StepStatus::Pending);
    }

    // ---- an absent metadata key in a `ready_when`, re-derived
    // (backlog f1bfc954, 2026-09-22) -------------------------------
    //
    // The invariant
    // `a-predicate-reading-another-steps-field-needs-that-key-to-exist`
    // was written on 2026-08-15 against an evaluator that RAISED on a
    // missing identifier and had no short-circuit, so one unreadable
    // clause took the whole predicate down. Both of those are gone —
    // `resolve_identifier` answers `Absent` (7b756357) and AND/OR
    // return on the left operand (151d1e04) — so the finding had to be
    // measured again rather than have its sentences patched. These
    // four tests ARE that measurement, and the invariant's note is
    // written from them.

    /// `decide` declares no `metadata_defaults`, so `outcome` is
    /// absent on it until (and unless) an executor writes one.
    fn absent_key_spec() -> WorkflowSpec {
        WorkflowSpec::platform_seed(
            "absent-key",
            "Absent key",
            "test",
            vec!["account".into()],
            vec![
                StepSpec {
                    title: "decide".into(),
                    kind: "task".into(),
                    ready_when: "true".into(),
                    ..Default::default()
                },
                StepSpec {
                    title: "ship".into(),
                    kind: "task".into(),
                    ready_when: "steps.decide.metadata.outcome = \"approved\"".into(),
                    ..Default::default()
                },
                StepSpec {
                    title: "rescue".into(),
                    kind: "task".into(),
                    ready_when: "steps.decide.metadata.outcome = \"approved\" OR steps.decide.done"
                        .into(),
                    ..Default::default()
                },
                StepSpec {
                    title: "guard".into(),
                    kind: "task".into(),
                    ready_when: "steps.decide.metadata.outcome != \"reject\"".into(),
                    ..Default::default()
                },
                StepSpec {
                    title: "marked".into(),
                    kind: "task".into(),
                    ready_when:
                        "steps.decide.metadata.outcome = \"approved\" AND job.metadata.merged = \"true\""
                            .into(),
                    ..Default::default()
                },
            ],
        )
    }

    #[test]
    fn an_absent_key_no_longer_takes_down_the_disjunction_around_it() {
        // THE HALF THAT DIED. This is the shape the 2026-08-15 note
        // called out as the one that "bites exactly the protocols
        // worth writing": a re-routing branch reachable from one
        // clause OR another. It no longer bites. The unreadable
        // clause is a clean false and the other disjunct decides.
        let spec = absent_key_spec();
        let subject = Subject::new("account", "a-1");
        let job_metadata = serde_json::Value::Object(Default::default());
        let mut steps =
            materialize_steps(&spec, &subject, JobId::new(), &job_metadata, StepId::new);

        // `decide` completes WITHOUT ever writing `outcome`.
        steps[0].status = StepStatus::Completed;
        steps[0].metadata = serde_json::json!({});
        reevaluate(&spec, &mut steps, &subject, &job_metadata);

        assert_eq!(
            steps[2].status,
            StepStatus::Ready,
            "the readable disjunct decides; the absent one is false, not an error"
        );
    }

    #[test]
    fn an_absent_key_reads_false_and_the_step_is_skipped_not_left_pending() {
        // THE HALF THAT SURVIVES, RESHAPED. The symptom is no longer
        // "pending forever": once every referenced step is terminal,
        // `reevaluate` skips the step. What survives is that the skip
        // is INDISTINGUISHABLE from the branch being honestly not
        // taken — an author who misspells a key, or reads one the
        // upstream step never declares, gets a silent Skipped that
        // looks exactly like a correct routing decision.
        let spec = absent_key_spec();
        let subject = Subject::new("account", "a-1");
        let job_metadata = serde_json::Value::Object(Default::default());
        let mut steps =
            materialize_steps(&spec, &subject, JobId::new(), &job_metadata, StepId::new);

        steps[0].status = StepStatus::Completed;
        steps[0].metadata = serde_json::json!({});
        reevaluate(&spec, &mut steps, &subject, &job_metadata);

        assert_eq!(
            steps[1].status,
            StepStatus::Skipped,
            "absent reads false and `decide` is terminal, so the step is skipped"
        );
    }

    #[test]
    fn a_negated_comparison_over_an_absent_key_opens_the_step_early() {
        // THE DIRECTION THE OLD NOTE HAD BACKWARDS, and the reason
        // this invariant still earns its place. `Absent` is UNEQUAL to
        // every literal, so `!=` over a key nobody has written yet is
        // TRUE. The step opens before the step it claims to depend on
        // has run at all — failing OPEN, not pending. The old
        // mechanism could only ever hold a step back.
        let spec = absent_key_spec();
        let subject = Subject::new("account", "a-1");
        let job_metadata = serde_json::Value::Object(Default::default());
        let steps = materialize_steps(&spec, &subject, JobId::new(), &job_metadata, StepId::new);

        assert_eq!(steps[0].status, StepStatus::Ready, "`decide` has not run");
        assert_eq!(
            steps[3].status,
            StepStatus::Ready,
            "`guard` is open already: absent != \"reject\" is true"
        );
    }

    #[test]
    fn a_job_metadata_clause_suppresses_the_skip_and_pending_forever_returns() {
        // WHERE "PENDING FOREVER" STILL LIVES. `reevaluate` refuses to
        // infer Skipped from a predicate that reads `job.metadata.*`,
        // because that metadata can be written at any time (aa9980c8).
        // So a predicate that mixes an unreadable step key with a job
        // marker gets neither: not ready, not skipped, no log line —
        // the original symptom, surviving in exactly this one shape.
        let spec = absent_key_spec();
        let subject = Subject::new("account", "a-1");
        let job_metadata = serde_json::json!({ "merged": "true" });
        let mut steps =
            materialize_steps(&spec, &subject, JobId::new(), &job_metadata, StepId::new);

        steps[0].status = StepStatus::Completed;
        steps[0].metadata = serde_json::json!({});
        reevaluate(&spec, &mut steps, &subject, &job_metadata);

        assert_eq!(
            steps[4].status,
            StepStatus::Pending,
            "the job-metadata clause suppresses the skip, so it holds Pending"
        );
    }

    /// A two-step chain used by the pairing tests below.
    fn pairing_spec() -> WorkflowSpec {
        WorkflowSpec::platform_seed(
            "chain",
            "Chain",
            "test",
            vec!["account".into()],
            vec![
                StepSpec {
                    title: "trigger".into(),
                    kind: "task".into(),
                    ready_when: "true".into(),
                    ..Default::default()
                },
                StepSpec {
                    title: "work".into(),
                    kind: "task".into(),
                    ready_when: "steps.trigger.done".into(),
                    ..Default::default()
                },
            ],
        )
    }

    /// THE SAFETY PROPERTY, AND THE REASON THIS CHANGE IS SHIPPABLE.
    ///
    /// Every healthy packet — slugs present, matching the spec, in
    /// order — must pair EXACTLY as index-pairing did. If this holds,
    /// the change is inert for all existing work and only alters the
    /// packets that were previously frozen.
    #[test]
    fn a_healthy_packet_pairs_to_the_identity() {
        let spec = pairing_spec();
        let subject = Subject::new("account", "a-1");
        let md = serde_json::Value::Object(Default::default());
        let steps = materialize_steps(&spec, &subject, JobId::new(), &md, StepId::new);

        assert_eq!(
            pair_steps(&spec, &steps),
            vec![Some(0), Some(1)],
            "a materialized packet must pair positionally, or this change is \
             not inert for existing work"
        );
        assert!(!steps_diverged_from_spec(&spec, &steps));
    }

    /// THE DEFECT THIS FIXES. A step appended to a live job used to
    /// misalign every pair after it, so `reevaluate` bailed and the job
    /// never advanced again — design review 32a4e70d, which surfaced
    /// only as "I finished it and it is still there".
    #[test]
    fn an_extra_step_no_longer_freezes_the_job() {
        let spec = pairing_spec();
        let subject = Subject::new("account", "a-1");
        let md = serde_json::Value::Object(Default::default());
        let mut steps = materialize_steps(&spec, &subject, JobId::new(), &md, StepId::new);

        // Someone POSTs a step onto the live job, between the two.
        let mut extra = steps[1].clone();
        extra.id = StepId::new();
        extra.spec_slug = Some("an-appended-step".into());
        extra.status = StepStatus::Pending;
        steps.insert(1, extra);

        steps[0].status = StepStatus::Completed;
        let changed = reevaluate(&spec, &mut steps, &subject, &md);

        assert_eq!(
            steps[2].status,
            StepStatus::Ready,
            "the real `work` step must still promote; before slug pairing this \
             job was frozen forever"
        );
        assert_eq!(
            changed,
            vec![2],
            "the returned indices must be JOB indices — callers persist steps[i]"
        );
    }

    /// AND THE WORSE HALF: misalignment did not only stall a job, it
    /// made the predicate context answer about the wrong step, because
    /// `build_context` keys by spec slug and used to read positionally.
    #[test]
    fn a_reordered_packet_answers_about_the_right_step() {
        let spec = pairing_spec();
        let subject = Subject::new("account", "a-1");
        let md = serde_json::Value::Object(Default::default());
        let mut steps = materialize_steps(&spec, &subject, JobId::new(), &md, StepId::new);
        steps.swap(0, 1);

        // `trigger` is complete; `work` is not. Positionally these are
        // now the other way round, so an index-paired context would
        // report steps.trigger.done from the `work` row.
        for s in steps.iter_mut() {
            if s.spec_slug.as_deref() == Some("trigger") {
                s.status = StepStatus::Completed;
            }
        }
        reevaluate(&spec, &mut steps, &subject, &md);

        let work = steps
            .iter()
            .find(|s| s.spec_slug.as_deref() == Some("work"))
            .expect("work step");
        assert_eq!(
            work.status,
            StepStatus::Ready,
            "steps.trigger.done must read the trigger row, whatever position \
             it occupies"
        );
    }

    /// A packet materialized before `spec_slug` existed has only its
    /// index. Falling back wholesale keeps those behaving exactly as
    /// they do today rather than half-pairing them, which would be a
    /// new failure mode rather than a fix.
    #[test]
    fn a_packet_without_slugs_still_pairs_by_index() {
        let spec = pairing_spec();
        let subject = Subject::new("account", "a-1");
        let md = serde_json::Value::Object(Default::default());
        let mut steps = materialize_steps(&spec, &subject, JobId::new(), &md, StepId::new);
        for s in steps.iter_mut() {
            s.spec_slug = None;
        }
        assert_eq!(pair_steps(&spec, &steps), vec![Some(0), Some(1)]);

        steps[0].status = StepStatus::Completed;
        reevaluate(&spec, &mut steps, &subject, &md);
        assert_eq!(steps[1].status, StepStatus::Ready);
    }

    #[test]
    fn reevaluate_never_skips_a_metadata_gated_outcome() {
        // aa9980c8: four ship-a-change Jobs closed with their Merged
        // outcome SKIPPED 134ms after boarding. The outcome's gate —
        // `steps.review.done AND job.metadata.merged = "true"` — was
        // false the instant review completed, and with `review`
        // terminal the re-evaluator inferred "provably unsatisfiable".
        // A predicate referencing job.metadata is NOT provable from
        // step terminality: the marker arrives later (the conductor
        // writes it at actual merge time). The step must stay Pending
        // — awaiting data — and promote once the marker lands.
        let spec = WorkflowSpec::platform_seed(
            "mini-ship",
            "Mini ship",
            "test",
            vec!["account".into()],
            vec![
                StepSpec {
                    title: "review".into(),
                    kind: "task".into(),
                    ready_when: "true".into(),
                    ..Default::default()
                },
                StepSpec {
                    title: "merged".into(),
                    kind: "outcome".into(),
                    ready_when: "steps.review.done AND job.metadata.merged = \"true\"".into(),
                    terminal: Some(Terminal {
                        outcome: "merged".into(),
                    }),
                    ..Default::default()
                },
            ],
        );
        let subject = Subject::new("account", "a-1");
        let no_marker = serde_json::Value::Object(Default::default());
        let mut steps = materialize_steps(&spec, &subject, JobId::new(), &no_marker, StepId::new);

        steps[0].status = StepStatus::Completed;
        let changed = reevaluate(&spec, &mut steps, &subject, &no_marker);
        assert!(
            changed.is_empty(),
            "no promotion and no skip before the marker: {changed:?}"
        );
        assert_eq!(
            steps[1].status,
            StepStatus::Pending,
            "metadata-gated outcome awaits its marker"
        );

        // The marker lands (the metadata write at actual merge time).
        let marker = serde_json::json!({ "merged": "true" });
        let changed = reevaluate(&spec, &mut steps, &subject, &marker);
        assert_eq!(changed, vec![1], "marker write promotes the outcome");
        assert_eq!(steps[1].status, StepStatus::Ready);
    }

    // -----------------------------------------------------------
    // Trigger provenance — complete the firing trigger, skip the rest
    // -----------------------------------------------------------

    #[test]
    fn admission_attribution_requires_no_separate_completion_evidence() {
        use super::{
            ActorId, Assurance, JobId, Step, StepRegistry, StepStatus, stamp_born_completions,
        };
        use serde_json::json;

        let mut trigger = Step::new(JobId::new(), "trigger", "Opened", 0);
        trigger.status = StepStatus::Completed;
        let time = chrono::Utc::now();
        let actor = ActorId::human("emp-filer");
        let registry = StepRegistry::v1();

        let mut human_only = trigger.clone();
        human_only.metadata = json!({ "human_only": true });
        let mut presence = trigger.clone();
        presence.assurance_required = Some(Assurance::Presence);
        let mut sign_off = trigger.clone();
        sign_off.sign_offs_required.push("operator".into());

        let steps = stamp_born_completions(
            vec![trigger.clone(), human_only, presence, sign_off],
            time,
            Some(&actor),
            &registry,
        );
        assert_eq!(steps[0].completed_by.as_ref(), Some(&actor));
        for protected in &steps[1..] {
            assert_eq!(protected.completed_by, None);
            assert_eq!(protected.completed_at, Some(time));
        }

        let unattributed = stamp_born_completions(vec![trigger.clone()], time, None, &registry);
        assert_eq!(unattributed[0].completed_by, None);

        let mut presence_type = registry.get("trigger").unwrap().clone();
        presence_type.assurance_floor = Assurance::Presence;
        let mut sign_off_type = registry.get("trigger").unwrap().clone();
        sign_off_type.sign_offs_required = &["operator"];
        for kind in [presence_type, sign_off_type] {
            let types = StepRegistry::from_types(vec![kind]);
            let protected =
                stamp_born_completions(vec![trigger.clone()], time, Some(&actor), &types);
            assert_eq!(protected[0].completed_by, None);
        }
    }

    /// Mirrors `ingredient-restock`: two `auto-on-materialize` triggers
    /// (threshold + forecast) fanning into one downstream task gated on
    /// either via `steps.a.done OR steps.b.done`.
    fn two_trigger_spec() -> WorkflowSpec {
        WorkflowSpec::platform_seed(
            "restock-2trig",
            "Restock (two triggers)",
            "test",
            vec!["vendor".into()],
            vec![
                StepSpec {
                    title: "trigger".into(),
                    kind: "trigger".into(),
                    ready_when: "true".into(),
                    metadata_defaults: serde_json::json!({
                        "trigger_name": "inventory-reorder-threshold"
                    }),
                    ..Default::default()
                },
                StepSpec {
                    title: "reorder-check".into(),
                    kind: "trigger".into(),
                    ready_when: "true".into(),
                    metadata_defaults: serde_json::json!({
                        "trigger_name": "demand-forecast-reorder"
                    }),
                    ..Default::default()
                },
                StepSpec {
                    title: "audit-stock".into(),
                    kind: "task".into(),
                    ready_when: "steps.trigger.done OR steps.reorder-check.done".into(),
                    ..Default::default()
                },
            ],
        )
    }

    #[test]
    fn materialize_preserves_the_spec_slug_beside_the_rendered_title() {
        // Machine callers (boss-step.sh, the deploy scripts) address a
        // step by its spec slug — "trigger", "audit-stock" — while
        // `title_template` renders display text. Materialisation used
        // to discard the slug, so every self-closing step call no-op'd
        // silently behind `|| true` (backlog 6c6b9e06). The slug and
        // the title are two facts; a step must carry both.
        let spec = two_trigger_spec();
        let subject = Subject::new("vendor", "v-1");
        let steps = materialize_steps_at(
            &spec,
            &subject,
            JobId::new(),
            &serde_json::Value::Object(Default::default()),
            StepId::new,
            None,
            Some(&StepRegistry::v1()),
        );
        for (spec_step, step) in spec.steps.iter().zip(&steps) {
            assert_eq!(
                step.spec_slug.as_deref(),
                Some(spec_step.title.as_str()),
                "the materialised step keeps the slug its spec declared"
            );
        }
    }

    #[test]
    fn materialize_completes_matching_trigger_skips_alternative() {
        // Provenance says the threshold trigger fired: it is born
        // Completed, the forecast alternative born Skipped, and the
        // downstream task promotes to Ready off the fired trigger — in
        // one materialization pass.
        let spec = two_trigger_spec();
        let subject = Subject::new("vendor", "v-1");
        let reg = StepRegistry::v1();
        let job_metadata = serde_json::json!({ "trigger_name": "inventory-reorder-threshold" });
        let steps = materialize_steps_at(
            &spec,
            &subject,
            JobId::new(),
            &job_metadata,
            StepId::new,
            None,
            Some(&reg),
        );
        assert_eq!(
            steps[0].status,
            StepStatus::Completed,
            "the fired (threshold) trigger is Completed"
        );
        assert_eq!(
            steps[1].status,
            StepStatus::Skipped,
            "the alternative (forecast) trigger is the branch not taken"
        );
        assert_eq!(
            steps[2].status,
            StepStatus::Ready,
            "downstream task is Ready off the fired trigger's .done"
        );
    }

    #[test]
    fn materialize_readies_an_absent_optional_flag_gate() {
        // 7b756357: a `NOT job.metadata.x` gate over an ABSENT flag
        // READIES (optional-flag-defaults-off), where the eval error
        // used to leave it pending forever and dead-letter its marker. A
        // `job.metadata.go = "true"` gate stays PENDING until go is set —
        // the job-metadata guard keeps it waiting rather than skipping.
        let spec = WorkflowSpec::platform_seed(
            "absent-gate",
            "Absent gate",
            "test",
            vec!["custom".into()],
            vec![
                StepSpec {
                    title: "opened".into(),
                    kind: "trigger".into(),
                    ready_when: "true".into(),
                    title_template: "Opened".into(),
                    ..Default::default()
                },
                StepSpec {
                    title: "act".into(),
                    kind: "task".into(),
                    ready_when: "NOT job.metadata.blocked".into(),
                    title_template: "Act".into(),
                    ..Default::default()
                },
                StepSpec {
                    title: "gated".into(),
                    kind: "task".into(),
                    ready_when: "job.metadata.go = \"true\"".into(),
                    title_template: "Gated".into(),
                    ..Default::default()
                },
            ],
        );
        let subject = Subject::new("custom", "c-1");
        let reg = StepRegistry::v1();
        let steps = materialize_steps_at(
            &spec,
            &subject,
            JobId::new(),
            &serde_json::Value::Object(Default::default()),
            StepId::new,
            None,
            Some(&reg),
        );
        assert_eq!(
            steps[0].status,
            StepStatus::Completed,
            "the lone trigger is born completed"
        );
        assert_eq!(
            steps[1].status,
            StepStatus::Ready,
            "NOT job.metadata.blocked over an absent flag readies (was pending-forever before 7b756357)"
        );
        assert_eq!(
            steps[2].status,
            StepStatus::Pending,
            "job.metadata.go = \"true\" over an absent flag stays pending, not skipped"
        );
    }

    #[test]
    fn materialize_with_no_provenance_fires_first_trigger() {
        // An operator-opened Job carries no `trigger_name`: the first
        // trigger fires (compat), the rest Skip — never all of them.
        let spec = two_trigger_spec();
        let subject = Subject::new("vendor", "v-1");
        let reg = StepRegistry::v1();
        let job_metadata = serde_json::Value::Object(Default::default());
        let steps = materialize_steps_at(
            &spec,
            &subject,
            JobId::new(),
            &job_metadata,
            StepId::new,
            None,
            Some(&reg),
        );
        assert_eq!(
            steps[0].status,
            StepStatus::Completed,
            "first trigger fires"
        );
        assert_eq!(steps[1].status, StepStatus::Skipped, "the rest Skip");
        assert_eq!(steps[2].status, StepStatus::Ready);
    }

    #[test]
    fn materialize_single_trigger_is_born_completed() {
        // The common case: one trigger → it is born Completed at open,
        // never transient Ready work.
        let spec = WorkflowSpec::platform_seed(
            "single-trig",
            "Single trigger",
            "test",
            vec!["account".into()],
            vec![
                StepSpec {
                    title: "trigger".into(),
                    kind: "trigger".into(),
                    ready_when: "true".into(),
                    ..Default::default()
                },
                StepSpec {
                    title: "work".into(),
                    kind: "task".into(),
                    ready_when: "steps.trigger.done".into(),
                    ..Default::default()
                },
            ],
        );
        let subject = Subject::new("account", "a-1");
        let reg = StepRegistry::v1();
        let job_metadata = serde_json::Value::Object(Default::default());
        let steps = materialize_steps_at(
            &spec,
            &subject,
            JobId::new(),
            &job_metadata,
            StepId::new,
            None,
            Some(&reg),
        );
        assert_eq!(
            steps[0].status,
            StepStatus::Completed,
            "sole trigger is born Completed"
        );
        assert_eq!(
            steps[1].status,
            StepStatus::Ready,
            "downstream promotes off it"
        );
    }

    #[test]
    fn materialize_without_registry_leaves_triggers_ready() {
        // The pure helper path (no registry) keeps the historical shape:
        // triggers materialize Ready. The live/sim create path always
        // passes the registry; this guards the no-arg `materialize_steps`
        // callers (tests, the dead trait default) from a behavior change.
        let spec = two_trigger_spec();
        let subject = Subject::new("vendor", "v-1");
        let job_metadata = serde_json::json!({ "trigger_name": "inventory-reorder-threshold" });
        let steps = materialize_steps(&spec, &subject, JobId::new(), &job_metadata, StepId::new);
        assert_eq!(steps[0].status, StepStatus::Ready);
        assert_eq!(steps[1].status, StepStatus::Ready);
    }

    // -----------------------------------------------------------
    // bootstrap_reconcile — InMemoryWorkflows
    // -----------------------------------------------------------

    /// Viable by construction — reconcile activates rows, so it runs
    /// the same gate publish does.
    fn reconcile_spec(kind: &str, label: &str) -> WorkflowSpec {
        let mut spec = seed_spec(kind);
        spec.label = label.to_string();
        spec.category = "platform".into();
        spec.subject_kinds = vec!["account".into()];
        spec
    }

    #[tokio::test]
    async fn bootstrap_reconcile_inserts_missing_kinds() {
        let registry = InMemoryWorkflows::for_fixture();
        let defaults = vec![reconcile_spec("workflow-design", "Design a Workflow")];
        let stats = registry
            .bootstrap_reconcile(&defaults, &test_actor(), Utc::now())
            .await
            .unwrap();
        assert_eq!(stats.inserted, 1);
        assert_eq!(stats.republished, 0);
        assert_eq!(stats.preserved, 0);
        assert_eq!(stats.unchanged, 0);
        let live = registry.get_active("workflow-design").await.unwrap();
        assert_eq!(live.label, "Design a Workflow");
        assert_eq!(live.version, 1);
        assert_eq!(live.status, WorkflowStatus::Active);
    }

    #[tokio::test]
    async fn bootstrap_reconcile_republishes_drift_as_a_new_version() {
        let registry = InMemoryWorkflows::for_fixture();
        // Seed a stale bootstrap row.
        let stale = reconcile_spec("workflow-design", "Old Label");
        registry
            .bootstrap_reconcile(&[stale], &test_actor(), Utc::now())
            .await
            .expect("seed bootstrap");
        // Defaults now carry the corrected label.
        let updated = reconcile_spec("workflow-design", "Design a Workflow");
        let stats = registry
            .bootstrap_reconcile(&[updated], &test_actor(), Utc::now())
            .await
            .expect("republish");
        assert_eq!(stats.inserted, 0);
        assert_eq!(stats.republished, 1);
        assert_eq!(stats.preserved, 0);
        assert_eq!(stats.unchanged, 0);

        let live = registry.get_active("workflow-design").await.unwrap();
        assert_eq!(live.label, "Design a Workflow", "drift should self-heal");
        // A changed body is a NEW version, not a rewrite of the old
        // one. This used to assert the opposite, and that is precisely
        // what defeated the version pin: Jobs opened under v1 kept
        // pointing at v1 while v1's body changed underneath them.
        assert_eq!(live.version, 2, "a changed body publishes a version");

        // The old version must still be readable, or a Job pinned to
        // it has nothing to resolve.
        let pinned = registry
            .get_version("workflow-design", 1)
            .await
            .expect("v1 still resolvable");
        assert_eq!(pinned.label, "Old Label", "v1 keeps the body it had");
        assert_eq!(pinned.status, WorkflowStatus::Retired);
    }

    /// Reconcile runs on EVERY boot. If an unchanged default still
    /// published, a restart loop would mint versions forever.
    #[tokio::test]
    async fn bootstrap_reconcile_republishes_only_on_a_real_change() {
        let registry = InMemoryWorkflows::for_fixture();
        let spec = reconcile_spec("workflow-design", "Design a Workflow");
        registry
            .bootstrap_reconcile(std::slice::from_ref(&spec), &test_actor(), Utc::now())
            .await
            .expect("seed");
        for _ in 0..3 {
            let stats = registry
                .bootstrap_reconcile(std::slice::from_ref(&spec), &test_actor(), Utc::now())
                .await
                .expect("reboot");
            assert_eq!(stats.republished, 0);
            assert_eq!(stats.unchanged, 1);
        }
        assert_eq!(
            registry
                .get_active("workflow-design")
                .await
                .unwrap()
                .version,
            1,
            "three boots with no change must not mint versions"
        );
    }

    #[tokio::test]
    async fn bootstrap_reconcile_preserves_operator_edits() {
        let registry = InMemoryWorkflows::for_fixture();
        // Operator-owned row: inserted via `seed`, NOT via reconcile,
        // so it lands without bootstrap ownership tracking.
        let mut operator_spec = reconcile_spec("workflow-design", "Operator Label");
        operator_spec.version = 1;
        operator_spec.status = WorkflowStatus::Active;
        registry.seed(operator_spec).expect("seed operator row");

        let updated = reconcile_spec("workflow-design", "Default Label");
        let stats = registry
            .bootstrap_reconcile(&[updated], &test_actor(), Utc::now())
            .await
            .unwrap();
        assert_eq!(stats.inserted, 0);
        assert_eq!(stats.republished, 0);
        assert_eq!(stats.preserved, 1);
        assert_eq!(stats.unchanged, 0);
        let live = registry.get_active("workflow-design").await.unwrap();
        assert_eq!(
            live.label, "Operator Label",
            "operator edits must survive reconcile"
        );
    }

    #[tokio::test]
    async fn bootstrap_reconcile_no_op_when_already_matching() {
        let registry = InMemoryWorkflows::for_fixture();
        let spec = reconcile_spec("workflow-design", "Design a Workflow");
        registry
            .bootstrap_reconcile(std::slice::from_ref(&spec), &test_actor(), Utc::now())
            .await
            .expect("seed");
        let stats = registry
            .bootstrap_reconcile(&[spec], &test_actor(), Utc::now())
            .await
            .unwrap();
        assert_eq!(stats.inserted, 0);
        assert_eq!(stats.republished, 0);
        assert_eq!(stats.preserved, 0);
        assert_eq!(stats.unchanged, 1);
    }

    // -----------------------------------------------------------
    // publish_authored — InMemoryWorkflows
    // -----------------------------------------------------------

    /// Review 922a514b F1: the row was visible before its author, and an
    /// export read in between vouched for the wrong one. The author lock
    /// is held here, so the writer stops at the author; the row must not
    /// be readable while it waits.
    #[test]
    fn an_authored_row_is_never_visible_before_its_author() {
        let registry = Arc::new(InMemoryWorkflows::for_fixture());
        let job = JobId::new();
        let held = registry.authors.lock().unwrap();
        let writer = std::thread::spawn({
            let registry = registry.clone();
            move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(registry.publish_authored(
                        seed_spec("authored"),
                        job,
                        &test_actor(),
                        Utc::now(),
                    ))
            }
        });
        let key = ("authored".to_string(), 1);
        // The writer ends in one of two places: holding the rows while it
        // waits (many refused looks in a row), or past them (a visible row).
        let (mut refused, mut seen_alone) = (0, false);
        while refused < 40 && !seen_alone && !writer.is_finished() {
            match registry.rows.try_lock() {
                Ok(rows) => {
                    refused = 0;
                    seen_alone = rows.contains_key(&key);
                }
                Err(_) => refused += 1,
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        drop(held);
        writer.join().expect("the writer").expect("publish");
        assert!(!seen_alone, "the row was readable while its author was not");
        assert!(registry.rows.lock().unwrap().contains_key(&key));
        assert_eq!(
            registry.authors.lock().unwrap().get(&key),
            Some(&format!("job-{job}"))
        );
    }

    #[tokio::test]
    async fn publish_authored_creates_v1_when_no_prior_rows() {
        let registry = InMemoryWorkflows::for_fixture();
        let spec = reconcile_spec("morning-brew", "Morning Brew");
        let job_id = JobId::new();

        let published = registry
            .publish_authored(spec, job_id, &test_actor(), Utc::now())
            .await
            .expect("publish");

        assert_eq!(published.kind, "morning-brew");
        assert_eq!(published.version, 1);
        assert_eq!(published.status, WorkflowStatus::Active);
        assert_eq!(
            published.authoring_job_id.expect("authoring set"),
            *job_id.inner().as_uuid(),
            "authoring_job_id must round-trip through publish"
        );

        let live = registry.get_active("morning-brew").await.unwrap();
        assert_eq!(live.version, 1);
    }

    #[tokio::test]
    async fn publish_authored_supersedes_prior_active_row() {
        let registry = InMemoryWorkflows::for_fixture();
        let job_a = JobId::new();
        let job_b = JobId::new();

        registry
            .publish_authored(
                reconcile_spec("morning-brew", "v1 label"),
                job_a,
                &test_actor(),
                Utc::now(),
            )
            .await
            .expect("first publish");
        let updated = registry
            .publish_authored(
                reconcile_spec("morning-brew", "v2 label"),
                job_b,
                &test_actor(),
                Utc::now(),
            )
            .await
            .expect("supersede");

        assert_eq!(updated.version, 2, "supersede must bump version");
        assert_eq!(updated.label, "v2 label");

        let active = registry.get_active("morning-brew").await.unwrap();
        assert_eq!(active.version, 2);
        assert_eq!(active.label, "v2 label");

        let v1 = registry.get_version("morning-brew", 1).await.unwrap();
        assert_eq!(v1.status, WorkflowStatus::Retired);
    }

    /// The signed insertion inventory never authorizes replacement of a
    /// kind that appeared after planning (69c8aee1).
    #[tokio::test]
    async fn an_absent_only_publish_refuses_a_differing_incumbent() {
        let registry = InMemoryWorkflows::for_fixture();
        let held = registry
            .publish_authored(
                reconcile_spec("bounded-kind", "Live author"),
                JobId::new(),
                &test_actor(),
                Utc::now(),
            )
            .await
            .unwrap();
        let before = registry.recorded_events();
        let result = registry
            .publish_authored_if_absent(
                reconcile_spec("bounded-kind", "Approved insertion"),
                JobId::new(),
                &test_actor(),
                Utc::now(),
            )
            .await;
        assert!(
            matches!(result, Err(WorkflowError::Conflict(_))),
            "{result:?}"
        );
        assert_eq!(registry.get_active("bounded-kind").await.unwrap(), held);
        assert_eq!(
            serde_json::to_value(registry.recorded_events()).unwrap(),
            serde_json::to_value(before).unwrap()
        );
    }

    #[tokio::test]
    async fn conditional_publication_keeps_historic_scratch_declarations() {
        let registry = InMemoryWorkflows::for_fixture();
        let actor = test_actor();
        let at = Utc::now();
        let mut historic = reconcile_spec("historic-scratch", "Historic scratch declaration");
        historic.metadata_schema = serde_json::json!({"immutable_fields": ["scratch.checkpoint"]});
        historic.status = WorkflowStatus::Active;
        historic.version = 1;
        historic.authoring_job_id = Some(*JobId::new().inner().as_uuid());
        registry
            .rows
            .lock()
            .unwrap()
            .insert((historic.kind.clone(), historic.version), historic.clone());

        let replay = registry
            .publish_authored_if_absent(historic.clone(), JobId::new(), &actor, at)
            .await
            .unwrap();
        assert_eq!(replay, historic);

        let mut fresh = historic.clone();
        fresh.kind = "new-scratch".into();
        let refused = registry
            .publish_authored_if_absent(fresh, JobId::new(), &actor, at)
            .await;
        assert!(
            matches!(refused, Err(WorkflowError::Unviable(_))),
            "{refused:?}"
        );
        assert_eq!(registry.list_active(None).await.unwrap(), vec![historic]);
        assert!(registry.recorded_events().is_empty());
    }

    #[tokio::test]
    async fn conditional_publication_keeps_historic_handoff_guarantees() {
        use boss_core::job::StepField;

        let registry = InMemoryWorkflows::for_fixture();
        let actor = test_actor();
        let at = Utc::now();
        let mut historic = reconcile_spec("historic-handoff", "Historic hand-off output");
        historic.steps[0].kind = crate::station_frames::AT_STATION.into();
        historic.steps[0].metadata_defaults = serde_json::json!({"station": "child"});
        historic.steps[0].fields.push(StepField {
            required: true,
            ..StepField::new("verdict", "string")
        });
        historic.metadata = serde_json::json!({
            "returns": {
                "version": 1,
                "outcomes": [{"outcome": "done", "required_fields": ["return_output.verdict"]}]
            },
            "packet_outputs": [
                {"step": "start", "field": "verdict", "packet_field": "return_output.verdict"}
            ]
        });
        historic.authoring_job_id = Some(*JobId::new().inner().as_uuid());
        registry
            .rows
            .lock()
            .unwrap()
            .insert((historic.kind.clone(), historic.version), historic.clone());

        let replay = registry
            .publish_authored_if_absent(historic.clone(), JobId::new(), &actor, at)
            .await
            .expect("the equal historic version is a read");
        assert_eq!(replay, historic);

        let mut fresh = historic.clone();
        fresh.kind = "new-handoff".into();
        let refused = registry
            .publish_authored_if_absent(fresh, JobId::new(), &actor, at)
            .await
            .unwrap_err();
        assert!(matches!(refused, WorkflowError::Unviable(problems)
                if problems.iter().any(|p| p.reason.contains("without a guaranteed packet output"))));
        assert_eq!(registry.list_active(None).await.unwrap(), vec![historic]);
        assert!(registry.recorded_events().is_empty());
    }

    #[tokio::test]
    async fn a_conditional_publication_event_uses_the_supplied_clock() {
        let registry = InMemoryWorkflows::for_fixture();
        let now = chrono::DateTime::parse_from_rfc3339("2026-09-20T02:03:04Z")
            .unwrap()
            .with_timezone(&Utc);
        let published = registry
            .publish_authored_if_absent(
                reconcile_spec("conditional-clock", "Clock provenance"),
                JobId::new(),
                &test_actor(),
                now,
            )
            .await
            .unwrap();
        let events = registry.recorded_events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].timestamp, now);
        assert_eq!(
            events[0].payload["created_at"],
            serde_json::to_value(published.created_at).unwrap()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn conditional_and_ordinary_writers_never_reuse_a_version() {
        for round in 0..16 {
            let registry = Arc::new(InMemoryWorkflows::for_fixture());
            let start = Arc::new(tokio::sync::Barrier::new(17));
            let kind = format!("conditional-mixed-{round}");
            let mut writers = Vec::new();
            for writer in 0..16 {
                let registry = registry.clone();
                let start = start.clone();
                let kind = kind.clone();
                writers.push(tokio::spawn(async move {
                    start.wait().await;
                    let spec = reconcile_spec(&kind, &format!("Writer {writer}"));
                    if writer % 2 == 0 {
                        registry
                            .publish_authored(spec, JobId::new(), &test_actor(), Utc::now())
                            .await
                            .unwrap()
                    } else {
                        registry
                            .create_draft(spec, &test_actor(), Utc::now())
                            .await
                            .unwrap()
                    }
                }));
            }
            start.wait().await;
            let conditional = registry
                .publish_authored_if_absent(
                    reconcile_spec(&kind, "Conditional insertion"),
                    JobId::new(),
                    &test_actor(),
                    Utc::now(),
                )
                .await;
            let mut versions = std::collections::HashSet::new();
            for writer in writers {
                let row = writer.await.unwrap();
                assert!(
                    versions.insert(row.version),
                    "round {round}: reused version {}",
                    row.version
                );
            }
            let rows = registry.list_versions(&kind).await.unwrap();
            assert_eq!(
                rows.len(),
                16 + usize::from(conditional.is_ok()),
                "round {round}: committed history conserved"
            );
        }
    }

    /// THE CONDITIONAL INSERT WAITS FOR A PUBLISH IN JUDGEMENT (backlog
    /// d5c59e57, 2026-11-10). A guarded publish runs its guard with the
    /// rows unlocked and refuses if the passkey baselines moved meanwhile
    /// (since b474a9281). The conditional insert wrote its Active v1
    /// without the publishing fence, so one landing in that window turned
    /// an ordinary publish into a "rows moved" Conflict: the test above
    /// flaked on it and turned gate d71bd165 red on a car that never
    /// touched this file. The guard here IS the window — it polls the
    /// conditional insert once while the publish holds its fence — so the
    /// interleaving is forced rather than hoped for.
    #[tokio::test]
    async fn a_conditional_insert_waits_for_a_publish_in_judgement() {
        use futures::FutureExt;
        let registry = InMemoryWorkflows::for_fixture();
        let kind = "conditional-in-the-window";
        let wrote_in_window = std::sync::Mutex::new(None);
        let guard = |_: Vec<WorkflowSpec>, _: WorkflowSpec| -> PublishVerdict {
            let inside = registry
                .publish_authored_if_absent(
                    reconcile_spec(kind, "Conditional insertion"),
                    JobId::new(),
                    &test_actor(),
                    Utc::now(),
                )
                .now_or_never();
            *wrote_in_window.lock().unwrap() = Some(inside.is_some());
            Box::pin(async { Ok(()) })
        };
        let published = registry
            .publish_authored_guarded(
                reconcile_spec(kind, "Ordinary publish"),
                JobId::new(),
                &guard,
                &test_actor(),
                Utc::now(),
            )
            .await
            .expect("a conditional insert in the guard's window must not refuse the publish");
        assert_eq!(published.version, 1);
        assert_eq!(
            *wrote_in_window.lock().unwrap(),
            Some(false),
            "the conditional insert finished while a publish held its fence"
        );
        // Run after the publish, it finds history and refuses, as it does
        // under the Pg adapter's table lock.
        let after = registry
            .publish_authored_if_absent(
                reconcile_spec(kind, "Conditional insertion"),
                JobId::new(),
                &test_actor(),
                Utc::now(),
            )
            .await;
        assert!(
            matches!(after, Err(WorkflowError::Conflict(_))),
            "{after:?}"
        );
        assert_eq!(registry.list_versions(kind).await.unwrap().len(), 1);
    }

    /// A RETIRE WAITS FOR A PUBLISH IN JUDGEMENT (backlog c00f305a,
    /// 2026-11-11). The follow-up the test above promised: retire flips
    /// an Active row to Retired, which moves that kind's passkey
    /// baseline, and it did so without the publishing fence — so a
    /// retire of ANY kind landing in a guarded publish's guard window
    /// refused that publish as "rows moved". The guard polls the retire
    /// once while the publish holds the fence, forcing the interleaving.
    #[tokio::test]
    async fn a_retire_waits_for_a_publish_in_judgement() {
        use futures::FutureExt;
        let registry = InMemoryWorkflows::for_fixture();
        let kind = "publish-beside-a-retire";
        let other = "retired-in-the-window";
        registry
            .bootstrap_reconcile(
                &[reconcile_spec(other, "Live until retired")],
                &test_actor(),
                Utc::now(),
            )
            .await
            .unwrap();
        let retired_in_window = std::sync::Mutex::new(None);
        let guard = |_: Vec<WorkflowSpec>, _: WorkflowSpec| -> PublishVerdict {
            let inside = registry
                .retire(other, &test_actor(), Utc::now())
                .now_or_never();
            *retired_in_window.lock().unwrap() = Some(inside.is_some());
            Box::pin(async { Ok(()) })
        };
        let published = registry
            .publish_authored_guarded(
                reconcile_spec(kind, "Ordinary publish"),
                JobId::new(),
                &guard,
                &test_actor(),
                Utc::now(),
            )
            .await
            .expect("a retire in the guard's window must not refuse the publish");
        assert_eq!(published.version, 1);
        assert_eq!(
            *retired_in_window.lock().unwrap(),
            Some(false),
            "the retire finished while a publish held its fence"
        );
        // Run after the publish, the retire goes ahead.
        registry
            .retire(other, &test_actor(), Utc::now())
            .await
            .unwrap();
        assert!(registry.get_active(other).await.is_err());
    }

    /// A BOOTSTRAP RECONCILE WAITS FOR A PUBLISH IN JUDGEMENT (backlog
    /// c00f305a, 2026-11-11). The reconcile inserts Active rows and
    /// republishes drifted ones, both of which move the passkey
    /// baselines a guarded publish compares around its unlocked guard,
    /// and it took no publishing fence. Forced as above: the guard polls
    /// a reconcile that would insert a new kind.
    #[tokio::test]
    async fn a_bootstrap_reconcile_waits_for_a_publish_in_judgement() {
        use futures::FutureExt;
        let registry = InMemoryWorkflows::for_fixture();
        let kind = "publish-beside-a-reconcile";
        let seeded = "seeded-in-the-window";
        let defaults = vec![reconcile_spec(seeded, "Seeded by the reconcile")];
        let reconciled_in_window = std::sync::Mutex::new(None);
        let guard = |_: Vec<WorkflowSpec>, _: WorkflowSpec| -> PublishVerdict {
            let inside = registry
                .bootstrap_reconcile(&defaults, &test_actor(), Utc::now())
                .now_or_never();
            *reconciled_in_window.lock().unwrap() = Some(inside.is_some());
            Box::pin(async { Ok(()) })
        };
        let published = registry
            .publish_authored_guarded(
                reconcile_spec(kind, "Ordinary publish"),
                JobId::new(),
                &guard,
                &test_actor(),
                Utc::now(),
            )
            .await
            .expect("a reconcile in the guard's window must not refuse the publish");
        assert_eq!(published.version, 1);
        assert_eq!(
            *reconciled_in_window.lock().unwrap(),
            Some(false),
            "the reconcile finished while a publish held its fence"
        );
        // Run after the publish, the reconcile seeds its kind.
        let stats = registry
            .bootstrap_reconcile(&defaults, &test_actor(), Utc::now())
            .await
            .unwrap();
        assert_eq!(stats.inserted, 1);
        assert_eq!(registry.get_active(seeded).await.unwrap().version, 1);
    }

    #[tokio::test]
    async fn reviewer_discard_never_exposes_absence_before_spending_identity() {
        let registry = Arc::new(InMemoryWorkflows::for_fixture());
        let kind = "reviewer-discard-boundary";
        let draft = registry
            .create_draft(reconcile_spec(kind, "Draft"), &test_actor(), Utc::now())
            .await
            .unwrap();
        let (exposed_absence, observed_rows_held) = {
            let history = registry.discarded_high_water.lock().unwrap();
            let worker_registry = registry.clone();
            let runtime = tokio::runtime::Handle::current();
            let worker = std::thread::spawn(move || {
                runtime.block_on(worker_registry.discard_draft(
                    kind,
                    draft.version,
                    &test_actor(),
                    Utc::now(),
                ))
            });
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            let mut exposed_absence = false;
            let mut observed_rows_held = false;
            while std::time::Instant::now() < deadline {
                match registry.rows.try_lock() {
                    Ok(rows) if !rows.keys().any(|(row_kind, _)| row_kind == kind) => {
                        exposed_absence = !history.contains_key(kind);
                        break;
                    }
                    Err(std::sync::TryLockError::WouldBlock) => observed_rows_held = true,
                    _ => {}
                }
                std::thread::yield_now();
            }
            drop(history);
            worker.join().unwrap().unwrap();
            (exposed_absence, observed_rows_held)
        };
        assert!(
            !exposed_absence,
            "discard exposed no row and no spent identity to the conditional writer's locking order"
        );
        assert!(
            observed_rows_held,
            "the discard must actually reach the held history boundary"
        );
        let before = registry.recorded_events();
        assert_eq!(before.len(), 2, "draft and discard each record one fact");
        assert!(matches!(
            registry
                .publish_authored_if_absent(
                    reconcile_spec(kind, "Conditional"),
                    JobId::new(),
                    &test_actor(),
                    Utc::now(),
                )
                .await,
            Err(WorkflowError::Conflict(_))
        ));
        assert_eq!(registry.recorded_events().len(), before.len());
        let authored = registry
            .publish_authored(
                reconcile_spec(kind, "Ordinary"),
                JobId::new(),
                &test_actor(),
                Utc::now(),
            )
            .await
            .unwrap();
        assert_eq!(authored.version, draft.version + 1);
        let next_draft = registry
            .create_draft(
                reconcile_spec(kind, "Next draft"),
                &test_actor(),
                Utc::now(),
            )
            .await
            .unwrap();
        assert_eq!(next_draft.version, authored.version + 1);
    }

    // -----------------------------------------------------------
    // platform_workflows — the code-resident Workflows reconciled into
    // the live registry on every boss-jobs-api start.
    // -----------------------------------------------------------

    #[test]
    fn pr_train_steps_close_on_evidence_not_on_readiness() {
        // pr-train moved to the bundle (e332a320), so read it from
        // where it now lives — which is also what a deployment seeds.
        let kinds = seedable_platform_workflows();
        let train = kinds
            .iter()
            .find(|k| k.kind == "pr-train")
            .expect("pr-train present in the platform bundle");

        // Every evidence step — one that carries required fields for
        // the conductor to fill — is the CONDUCTOR'S, born assigned to
        // it through an `individual` audience (backlog af796788). Until
        // 2026-09-18 the gate here was `authority_role = platform-admin`,
        // against the sim workforce role-matching an ungated step and
        // closing a train on fiction; that concern is now held by the
        // workforce's partition rule (88798c96: a real row is never the
        // sim's), and the role had a cost of its own — the dispatcher's
        // executes-lane nominated every such step to the agent alias.
        // Property-based, not kind-named (ADR-0021): "has evidence
        // fields, is not a terminal" IS the conductor-closed set,
        // whatever kinds those steps declare.
        let evidence_steps: Vec<_> = train
            .steps
            .iter()
            .filter(|s| s.terminal.is_none() && !s.fields.is_empty())
            .collect();
        assert!(
            evidence_steps.len() >= 6,
            "collect/assemble/pr/ci/merged/deployed all carry evidence fields"
        );
        for s in &evidence_steps {
            assert_eq!(
                s.selectors().assignee_id.as_deref(),
                Some("automation:train-conductor"),
                "evidence step `{}` is the conductor's: born assigned to it, so neither \
                 the executes-lane nor a role queue can hand it to anyone else",
                s.title
            );
            assert_eq!(
                s.selectors().authority_role,
                None,
                "evidence step `{}` declares no role — a role with no assignee is what \
                 nominated every train step to the agent alias",
                s.title
            );
        }

        // `merged` closes on evidence, not readiness: it must NOT be a
        // terminal — the dispatcher's complete-on-ready rule fires
        // ready terminals, which is exactly how ship-a-change Jobs
        // came to read "merged" while their PR was still open — and it
        // must demand the observed merge commit.
        let merged = train
            .steps
            .iter()
            .find(|s| s.title == "merged")
            .expect("merged step present");
        assert!(
            merged.terminal.is_none(),
            "a terminal `merged` would be auto-completed the moment it became ready"
        );
        assert!(
            merged
                .fields
                .iter()
                .any(|f| f.name == "merge_ref" && f.required),
            "the merge commit is the evidence; without it the step is a claim"
        );

        // The empty-window bail-out needs the conductor's explicit
        // marker — collect.done alone would cancel every train the
        // moment it collected.
        let cancelled = train
            .steps
            .iter()
            .find(|s| s.title == "cancelled")
            .expect("cancelled outcome present");
        assert!(
            cancelled.ready_when.contains("job.metadata.empty"),
            "cancelled must be marker-gated; ready_when = {:?}",
            cancelled.ready_when
        );
    }

    #[test]
    fn ship_a_change_merged_waits_for_the_actual_merge() {
        // The dispatcher completes any ready terminal, so an outcome
        // gated on `steps.review.done` alone fires when review
        // completes — Job 606b40fb read "merged" while its PR was
        // still open. The merge-evidence gate now lives on `proven`
        // (the terminal fires on the PROOF, David 2026-08-19:
        // "merged" must mean visible in prod, not landed on main),
        // so this guard follows it: the chain terminal ← proven ←
        // merge marker must be unbroken, or the dispatcher closes
        // Jobs on review completion again.
        // READ FROM THE BUNDLE, because that is where the protocol
        // lives now. Repointed rather than deleted when ship-a-change
        // converted to data: the guarantee is about the PROTOCOL, not
        // about which file holds it, and a conversion that quietly
        // dropped this assertion would have removed the guard while
        // the flow it guards kept running.
        let kinds = crate::seed_loader::load_workflows(super::platform_bundle_path())
            .expect("the platform bundle parses");
        let ship = kinds
            .iter()
            .find(|k| k.kind == "ship-a-change")
            .expect("ship-a-change present in the bundle");
        let proven = ship
            .steps
            .iter()
            .find(|s| s.title == "proven")
            .expect("proven step present");
        assert!(
            proven.ready_when.contains("job.metadata.merged"),
            "proven must wait for merge evidence; ready_when = {:?}",
            proven.ready_when
        );
        let merged = ship
            .steps
            .iter()
            .find(|s| s.title == "merged")
            .expect("merged outcome present");
        assert!(
            merged.ready_when.contains("steps.proven.done"),
            "the terminal must wait for the prod proof; ready_when = {:?}",
            merged.ready_when
        );
        // The proof itself cannot evaporate into a completed step.
        assert!(
            proven
                .fields
                .iter()
                .any(|f| f.name == "verified" && f.required),
            "proven must require the `verified` evidence at done"
        );
    }

    #[test]
    fn platform_workflows_carries_the_shipped_meta_kinds() {
        // THE ROSTER IS EMPTY, and this is the assertion that keeps it
        // that way. The count only ever went down — a kind left for
        // infra/platform/workflows/ and never came back — and on
        // 2026-09-11 the last four went: `design-doc-review` and the
        // three `maintenance_spec` chores. A protocol here is one that
        // cannot be changed without building and shipping a binary, and
        // one `bootstrap_reconcile` rewrites if an operator edits the
        // live row.
        //
        // Keeping the test rather than deleting it with its subject is
        // deliberate: zero is a value something has to hold, and a new
        // platform protocol arriving as a Rust literal has to delete
        // this line to do it. `infra/lint/the-live-protocols-are-the-
        // authored-protocols.sh` says the same thing about the same
        // function from outside the crate.
        let kinds = platform_workflows();
        assert!(
            kinds.is_empty(),
            "a platform protocol is a file under infra/platform/workflows/, not a Rust \
             literal — found {:?}",
            kinds.iter().map(|k| &k.kind).collect::<Vec<_>>()
        );
        // NO TENANT NOUNS IN CORE. David, 2026-08-16: "We don't want
        // brewery nouns in core no matter what. But most nouns should
        // be data anyway, so that was its own class of problem."
        //
        // Two problems were tangled in protocols-as-data Q5. The FORM
        // problem — protocols as Rust literals — is now finished: the
        // roster is empty. The LAYER problem — a tenant's vocabulary
        // shipping in Tier 1 — is never acceptable and does NOT go away
        // with the literals, because the platform BUNDLE is Tier 1 data
        // that every deployment seeds regardless of what it models. So
        // the denylist follows the protocols to where they now live: an
        // empty roster would have made it vacuous, which is how a guard
        // quietly stops covering what it was written for.
        //
        // `tier-import-audit.sh` cannot see this class. It checks crate
        // DEPENDENCIES, and a brewery noun in a core crate or a core
        // data file adds no dependency at all.
        //
        // The list is the brewery and used-device-shop vocabularies
        // that have historically appeared here. Deliberately a
        // denylist rather than a shape rule: "is this noun
        // tenant-specific" is a judgement, and encoding a bad guess as
        // a lint would block legitimate platform kinds.
        let bundled_kinds = crate::seed_loader::load_workflows(super::platform_bundle_path())
            .expect("the platform bundle parses");
        for tenant_noun in [
            "sale",
            "morning-brew",
            "morning-brew-ipa",
            "morning-brew-stout",
            "wholesale-keg-order",
            "direct-shop-order",
            "ingredient-restock",
            "refurb-used",
            "refurb-device",
        ] {
            assert!(
                !bundled_kinds.iter().any(|k| k.kind == tenant_noun),
                "`{tenant_noun}` is a TENANT noun and must not ship in the PLATFORM \
                 bundle — tenant kinds seed from examples/<tenant>/seeds/workflows.toml, \
                 and a brewery vocabulary in Tier 1 is the leak CLAUDE.md §10 names, \
                 whether it arrives as a Rust literal or as platform data. \
                 tier-import-audit.sh cannot catch this: a hardcoded noun adds no \
                 crate dependency."
            );
        }

        // The boundary declaration is the whole point of the kind, so
        // it gets pinned rather than left to the generic viability
        // lint. `excludes` optional would make the step completable
        // without saying what the change leaves out, which is the one
        // sentence that keeps a change small.
        // ship-a-change moved to the bundle, so the assertions follow
        // it there rather than lapsing — the same treatment
        // regenerate-deployment got below. A guarantee that stops being
        // checked because its subject changed file is a guarantee that
        // was never really held.
        let ship = bundled_kinds
            .iter()
            .find(|k| k.kind == "ship-a-change")
            .expect("ship-a-change present in the bundle");
        let scope = ship
            .steps
            .iter()
            .find(|s| s.title == "scope")
            .expect("scope step present");
        assert_eq!(
            scope.authority_role.as_deref(),
            Some("platform-admin"),
            "an ungated scope step gets role-matched and completed by the simulated \
             workforce, and the audit trail then says a person chose the boundary"
        );
        for field in ["summary", "excludes"] {
            let f = scope
                .fields
                .iter()
                .find(|f| f.name == field)
                .unwrap_or_else(|| panic!("scope declares `{field}`"));
            assert!(f.required, "`{field}` is required at done");
        }

        // The step this Workflow exists for. Five stale-binary
        // incidents in one day is what "verify the artifacts" is
        // guarding, and an optional field would be skipped under
        // exactly the conditions that produce them.
        //
        // `regenerate-deployment` moved to the bundle, so the
        // assertions follow it there rather than lapsing. A guarantee
        // that stops being checked because its subject moved house is
        // a guarantee that was deleted quietly.
        let regen = bundled_kinds
            .iter()
            .find(|k| k.kind == "regenerate-deployment")
            .expect("regenerate-deployment present in the bundle");
        let artifacts = regen
            .steps
            .iter()
            .find(|s| s.title == "artifacts")
            .expect("artifacts step present");
        assert!(
            artifacts
                .fields
                .iter()
                .any(|f| f.name == "verified" && f.required),
            "`verified` must be required at done"
        );
        // The two moments that must not happen without a person: the
        // decision to regenerate, and the destruction itself.
        for gated in ["scope", "reset"] {
            let step = regen
                .steps
                .iter()
                .find(|s| s.title == gated)
                .unwrap_or_else(|| panic!("`{gated}` step present"));
            assert_eq!(
                step.authority_role.as_deref(),
                Some("platform-admin"),
                "`{gated}` must wait for a person — an ungated step gets role-matched \
                 and completed by the simulated workforce"
            );
        }

        // No terminal may be ready on nothing but a prior step.
        //
        // The viability lint proves a terminal is REACHABLE; it cannot
        // say whether reaching it is deliberate. `ship-a-change` had
        // an `abandoned` step gated only on `steps.scope.done`, which
        // passed the lint and then closed the first Job ever filed
        // against the Workflow: an ungated terminal that is ready is
        // one the dispatcher completes, so `complete-marker-on-step-
        // ready` fired the instant scope finished, skipped
        // build/gate/review, and shut the Job seconds after it opened.
        //
        // The rule: an escape-hatch terminal needs a condition a
        // PERSON supplies. A disposition on a fork step counts; so
        // does a job-metadata marker. Bare step-completion does not.
        for wf in &kinds {
            for step in wf.steps.iter().filter(|s| s.terminal.is_some()) {
                let rw = &step.ready_when;
                // Terminals that conclude real work are fine gated on
                // the steps that did it. This targets the ones whose
                // whole purpose is to bail out.
                if !matches!(
                    step.title.as_str(),
                    "abandoned" | "declined" | "duplicate" | "stale"
                ) {
                    continue;
                }
                assert!(
                    rw.contains("metadata"),
                    "{}/{}: an escape-hatch terminal ready on step state alone gets \
                     auto-completed the moment it becomes ready — it needs a marker a \
                     person sets. ready_when = {rw:?}",
                    wf.kind,
                    step.title
                );
            }
        }

        // The two routes that justify this being its own Workflow
        // rather than user-feedback wearing a different label. Both
        // came out of triaging the old roadmap: one item was dead because the
        // world moved (`stale`), another had a stale rationale but a
        // live defect (`verify`). Drop either and a backlog rots into
        // fiction with nowhere to record why.
        // Follows the kind into the bundle, like the regenerate-deployment
        // assertions above. A guarantee that lapses because its subject
        // moved house is a guarantee that was deleted quietly.
        let backlog = bundled_kinds
            .iter()
            .find(|k| k.kind == "backlog-item")
            .expect("backlog-item present in the bundle");
        let triage = backlog
            .steps
            .iter()
            .find(|s| s.title == "triage")
            .expect("triage step present");
        let disposition = triage
            .fields
            .iter()
            .find(|f| f.name == "disposition")
            .expect("disposition field");
        for route in ["stale", "verify"] {
            assert!(
                disposition.field_type.split('|').any(|v| v == route),
                "`{route}` must be a disposition — it is why this is not user-feedback"
            );
        }
        // Evidence is what separates triage from filing: every route
        // here is a claim about code that may have moved since the
        // item was written.
        assert!(
            triage
                .fields
                .iter()
                .any(|f| f.name == "evidence" && f.required),
            "`evidence` must be required at done"
        );

        let design = bundled_kinds
            .iter()
            .find(|k| k.kind == "workflow-design")
            .expect("workflow-design present in the bundle");
        assert_eq!(design.version, 1);
        assert_eq!(design.status, WorkflowStatus::Active);
        assert_eq!(design.subject_kinds, vec!["custom".to_string()]);
        assert_eq!(design.owning_team, "platform");

        // From the bundle since 2026-09-11, like every other protocol.
        let review = bundled_kinds
            .iter()
            .find(|k| k.kind == "design-doc-review")
            .expect("design-doc-review present in the bundle");
        assert_eq!(review.version, 1);
        assert_eq!(review.status, WorkflowStatus::Active);

        // Feedback is a Job like any other work: its Subject is the
        // surface it is about, which is what makes "what have people
        // said about this page" answerable from Subject history.
        // From the bundle now (e332a320) — the roster no longer carries
        // it, and the bundle is what a deployment seeds.
        let seeded = seedable_platform_workflows();
        let feedback = seeded
            .iter()
            .find(|k| k.kind == "user-feedback")
            .expect("user-feedback present in the platform bundle");
        assert_eq!(feedback.version, 1);
        assert_eq!(feedback.status, WorkflowStatus::Active);
        assert_eq!(feedback.subject_kinds, vec!["custom".to_string()]);
        // submitted -> triage -> one branch per disposition -> a
        // terminal. Asserting the fork rather than a step count: what
        // matters is that triage HAS somewhere to route to, since a
        // triage step with a single successor is a checkbox, which is
        // what this spec shipped as first.
        let triage = feedback
            .steps
            .iter()
            .find(|s| s.title == "triage")
            .expect("triage step present");
        let disposition = triage
            .fields
            .iter()
            .find(|f| f.name == "disposition")
            .expect("triage declares a disposition field");
        assert!(
            disposition.required,
            "triage must not be completable without choosing a route"
        );
        let values: Vec<&str> = disposition.field_type.split('|').collect();
        assert!(
            values.len() >= 2,
            "a fork needs at least two dispositions, got {values:?}"
        );
        // Every declared disposition has a step gated on it. The
        // viability lint proves this too; asserting it here names the
        // offending value instead of failing a whole-registry check.
        for v in &values {
            let needle = format!("disposition = \"{v}\"");
            assert!(
                feedback
                    .steps
                    .iter()
                    .any(|s| s.ready_when.contains(&needle)),
                "disposition `{v}` has no successor — a Job routed there would strand"
            );
        }
        assert!(
            feedback.steps.iter().any(|s| s.terminal.is_some()),
            "must have a terminal step or feedback Jobs never close"
        );
    }

    #[test]
    fn a_maintenance_protocol_states_its_category() {
        // `category` is a GROUPING KEY; `description` is the prose.
        // `maintenance_spec` took `(kind, label, description)` and
        // handed the third argument to `platform_seed`'s CATEGORY
        // slot, so all three shipped chores carried a unique sentence
        // where the grouping key belongs and NULL where the prose
        // belongs — three singleton categories on any surface that
        // groups or filters by one, and no description anywhere.
        //
        // "platform" is not a grouping invented here: it is what every
        // platform Workflow uses — all of
        // infra/platform/workflows/*.toml, e.g. maintenance-files-gc,
        // which puts "The 04:16 file_refs GC sweep (boss-files-gc)." in
        // `description` and "platform" in `category`.
        //
        // This lived in CODE, and bootstrap_reconcile re-asserts a code
        // spec on every boot, so it could not drift back on its own and
        // every new deployment reproduced it. That is the concrete cost
        // that moved these three out of `platform_workflows()` on
        // 2026-09-11, so the check follows them to the bundle — where it
        // now ranges over EVERY platform protocol rather than the three
        // that happened to be literals.
        let kinds = crate::seed_loader::load_workflows(super::platform_bundle_path())
            .expect("the platform bundle parses");
        // The three named kinds below keep this test from passing over an
        // EMPTY bundle, but they are a floor of three against a bundle of
        // forty-six: thinned to just them, forty-plus protocols would go
        // unchecked and this would still be green. Measured — it does.
        boss_testing::assert_roster_floor!(
            kinds,
            30,
            "the platform protocol bundle at {} (46 on 2026-09-11)",
            super::platform_bundle_path()
        );
        for spec in &kinds {
            assert_eq!(
                spec.category, "platform",
                "{}: `category` is the grouping key every platform Workflow shares — \
                 a sentence here groups the kind with nothing. Prose belongs in \
                 `description`.",
                spec.kind
            );
        }

        for (kind, expected) in [
            (
                "maintenance-backup",
                "The 03:00 backup run — configs, Postgres dump, kanidm state.",
            ),
            (
                "maintenance-audit-integrity",
                "The 03:00 chain scan + event-kind drift guard.",
            ),
            (
                "maintenance-ledger-replay",
                "The 03:30 rooted-at-audit-log replay comparison.",
            ),
        ] {
            let spec = kinds
                .iter()
                .find(|k| k.kind == kind)
                .unwrap_or_else(|| panic!("`{kind}` present in the platform bundle"));
            assert_eq!(
                spec.description.as_deref(),
                Some(expected),
                "`{kind}`'s prose must reach the `description` column"
            );
        }
    }

    #[test]
    fn design_doc_review_materializes_doc_path_from_the_subject() {
        // The review-design step's doc_path must be stamped AT
        // materialization, atomically, from the Job's subject (the doc
        // path IS the subject id). The pre-fix seed defaulted it to ""
        // and left a second SPA PUT to fill it in — which lost a
        // read-overlay-write race against dispatcher assignment and
        // the sim workforce's completion, and terminal-metadata
        // immutability then sealed the empty value forever
        // ("Failed to load doc: step.metadata.doc_path is empty",
        // 2026-07-14).
        //
        // Read from the bundle since 2026-09-11: the kind is authored at
        // infra/platform/workflows/design-doc-review.toml, and a
        // materialization contract this specific is exactly what a
        // conversion could have dropped.
        let kinds = crate::seed_loader::load_workflows(super::platform_bundle_path())
            .expect("the platform bundle parses");
        let review = kinds
            .iter()
            .find(|k| k.kind == "design-doc-review")
            .expect("design-doc-review present in the bundle");

        let subject = Subject::new("custom", "docs/design/transactional-audit-log.md");
        let job_id = JobId::new();
        let job_metadata = serde_json::Value::Object(Default::default());
        let mut counter = 0u32;
        let steps = materialize_steps(review, &subject, job_id, &job_metadata, || {
            counter += 1;
            StepId::from_uuid(Uuid::from_u128(counter as u128))
        });

        // Spec order: open → review → reviewed (positional, matching
        // the sibling platform-kind step tests).
        let review_step = &steps[1];
        assert_eq!(review_step.kind, "review-design");
        assert_eq!(
            review_step
                .metadata
                .get("doc_path")
                .and_then(|v| v.as_str()),
            Some("docs/design/transactional-audit-log.md"),
            "doc_path must be the subject id at birth, not a later fill-in: {:?}",
            review_step.metadata
        );
    }

    /// WAS `..._in_four_steps`, and the count was the wrong pin.
    ///
    /// It held a real contract — the alternative, dropping the test with
    /// the kind, is how a lifecycle quietly becomes whatever the TOML
    /// says — but it stated that contract as a LENGTH, which is
    /// satisfied by the wrong four steps and broken by a right fifth.
    /// 8686485c added that fifth: a rejected spec reached `publish`
    /// exactly as an approved one did, and had no terminal of its own.
    /// So the assertions below name the lifecycle, the gate on the
    /// decision, and the second terminal — the things that would
    /// actually be wrong if this kind drifted.
    #[test]
    fn platform_workflows_steps_run_design_to_publish_or_to_a_rejection() {
        // `workflow-design` is bundle-supplied now, so the lifecycle is
        // asserted where the lifecycle lives. The alternative — dropping
        // the test with the kind — is how a four-step contract quietly
        // becomes whatever the TOML happens to say.
        let kinds = crate::seed_loader::load_workflows(super::platform_bundle_path())
            .expect("the platform bundle parses");
        let design = kinds
            .iter()
            .find(|k| k.kind == "workflow-design")
            .expect("workflow-design present in the bundle");
        // v2: flat steps, DAG implicit in ready_when. The lifecycle is
        // author → validate → approve(sign-off) → publish(terminal).
        let steps = &design.steps;
        let step = |slug: &str| {
            steps
                .iter()
                .find(|s| s.title == slug)
                .unwrap_or_else(|| panic!("workflow-design has a `{slug}` step"))
        };
        assert_eq!(step("author").kind, "task");
        assert_eq!(step("validate").kind, "task");
        assert_eq!(step("approve").kind, "sign-off");
        assert_eq!(
            step("approve").sign_offs_required,
            vec!["workflow-approver".to_string()]
        );
        assert_eq!(
            step("approve").authority_role.as_deref(),
            Some("workflow-approver"),
            "approval is the operational-leader `workflow-approver` authority, \
             not platform-admin alone"
        );
        assert_eq!(step("publish").kind, "workflow-publish");
        assert!(
            step("publish").terminal.is_some(),
            "publish is a terminal step"
        );
        // THE DECISION IS READ. A bare `steps.approve.done` here is the
        // defect 8686485c measured: it published whatever the approver
        // decided, rejections included.
        assert!(
            step("publish")
                .ready_when
                .contains("steps.approve.metadata.decision"),
            "publish must read the approver's decision, not merely wait for the \
             step: ready_when = `{}`",
            step("publish").ready_when
        );
        // …AND A REJECTION HAS SOMEWHERE TO GO. Gating publish without
        // this leaves a rejected packet open forever.
        assert!(
            step("not-published").terminal.is_some(),
            "a decision that is not `approved` needs its own terminal"
        );

        // design-doc-review joined the bundle on 2026-09-11, so this no
        // longer reads two registries — there is one left.
        let review = kinds
            .iter()
            .find(|k| k.kind == "design-doc-review")
            .expect("design-doc-review present in the bundle");
        assert_eq!(review.steps.len(), 3, "review lifecycle has 3 steps");
    }

    // `platform_workflows_passes_validate_all` lived here until
    // 2026-09-11 and was deleted with the last literal. An empty roster
    // made it assert nothing while still reading green, which is the
    // "a check nobody reads is a check that is not running" shape in its
    // quietest form. The property did not move: the same lint runs over
    // the same protocols in `the_bundle_is_as_viable_as_the_code` above,
    // and over every row a deployment seeds in
    // `platform_bundle.rs::every_bundled_workflow_is_viable`.

    #[test]
    fn every_shipped_platform_spec_round_trips_through_json() {
        // The wire shape used by HTTP handlers + the audit_log
        // payload must round-trip cleanly. If anything in the
        // platform spec drifts from the deserializer's expectations
        // (a missing #[serde] attribute on a new WorkflowSpec
        // field, say), this test is the early-warning line.
        //
        // WAS `platform_workflows_round_trip_through_json`, over the
        // Rust roster, which is empty since 2026-09-11. The specs a
        // deployment actually puts on the wire are the bundle's, so
        // `seedable_platform_workflows()` is both the honest subject and
        // a strictly larger one.
        let kinds = seedable_platform_workflows();
        assert!(!kinds.is_empty(), "an empty set would prove nothing");
        for original in kinds {
            let wire = serde_json::to_value(&original).expect("serialize");
            let decoded: WorkflowSpec = serde_json::from_value(wire).expect("deserialize");
            assert_eq!(decoded.kind, original.kind);
            assert_eq!(decoded.steps.len(), original.steps.len());
        }
    }

    #[tokio::test]
    async fn publish_authored_flips_row_out_of_bootstrap_ownership() {
        // Sequence: bootstrap reconcile → operator publish via Job →
        // next reconcile must preserve the operator-published row.
        let registry = InMemoryWorkflows::for_fixture();
        registry
            .bootstrap_reconcile(
                &[reconcile_spec("morning-brew", "Bootstrap Label")],
                &test_actor(),
                Utc::now(),
            )
            .await
            .expect("seed bootstrap");

        registry
            .publish_authored(
                reconcile_spec("morning-brew", "Job-Authored Label"),
                JobId::new(),
                &test_actor(),
                Utc::now(),
            )
            .await
            .expect("publish via Job");

        let stats = registry
            .bootstrap_reconcile(
                &[reconcile_spec("morning-brew", "Default Label")],
                &test_actor(),
                Utc::now(),
            )
            .await
            .expect("reconcile after publish");
        assert_eq!(
            stats.preserved, 1,
            "publish_authored must flip the row out of bootstrap ownership"
        );
        let live = registry.get_active("morning-brew").await.unwrap();
        assert_eq!(live.label, "Job-Authored Label");
    }

    // -----------------------------------------------------------
    // Registry events — every write records an outbox event with
    // the row (protocol-policy-publish.md, Constraints). The
    // InMemory adapter collects what the Pg adapter records inside
    // the row transaction; `recorded_events()` is the test window.
    // -----------------------------------------------------------

    #[tokio::test]
    async fn publish_records_exactly_one_published_event() {
        let reg = InMemoryWorkflows::for_fixture();
        let actor = test_actor();
        reg.create_draft(seed_spec("repair"), &actor, Utc::now())
            .await
            .unwrap();
        let published = reg.publish("repair", &actor, Utc::now()).await.unwrap();

        let events: Vec<_> = reg
            .recorded_events()
            .into_iter()
            .filter(|e| e.kind == crate::events::WORKFLOW_PUBLISHED)
            .collect();
        assert_eq!(
            events.len(),
            1,
            "publish must record exactly one jobs.kind.published"
        );
        let payload = &events[0].payload;
        // The actor rides as `_actor` in EventStamp's exact shape —
        // a Human serializes as the bare employee id.
        assert_eq!(payload["_actor"], "emp-test");
        // The payload IS the promoted spec.
        assert_eq!(payload["kind"], "repair");
        assert_eq!(payload["version"], published.version);
        assert_eq!(payload["status"], "active");
    }

    #[tokio::test]
    async fn create_draft_records_draft_saved() {
        let reg = InMemoryWorkflows::for_fixture();
        let draft = reg
            .create_draft(seed_spec("repair"), &test_actor(), Utc::now())
            .await
            .unwrap();

        let events = reg.recorded_events();
        assert_eq!(events.len(), 1, "one write, one event");
        assert_eq!(events[0].kind, crate::events::WORKFLOW_DRAFT_SAVED);
        assert_eq!(events[0].payload["kind"], "repair");
        assert_eq!(events[0].payload["version"], draft.version);
        assert_eq!(events[0].payload["status"], "draft");
    }

    #[tokio::test]
    async fn retire_records_once_and_stays_silent_when_already_retired() {
        let reg = InMemoryWorkflows::for_fixture();
        let actor = test_actor();
        reg.create_draft(seed_spec("repair"), &actor, Utc::now())
            .await
            .unwrap();
        reg.publish("repair", &actor, Utc::now()).await.unwrap();

        reg.retire("repair", &actor, Utc::now()).await.unwrap();
        // Second retire is the idempotent no-op path: rows_affected
        // is 0, so no event — the log records what happened, and
        // nothing happened (transactional-audit-log.md discipline).
        reg.retire("repair", &actor, Utc::now()).await.unwrap();

        let retired: Vec<_> = reg
            .recorded_events()
            .into_iter()
            .filter(|e| e.kind == crate::events::WORKFLOW_RETIRED)
            .collect();
        assert_eq!(
            retired.len(),
            1,
            "idempotent retire must not record a second event"
        );
        assert_eq!(retired[0].payload["kind"], "repair");
        assert_eq!(retired[0].payload["status"], "retired");
    }

    /// Backlog 50ded63d: a rejection is on the record once, carrying
    /// the row it rejected; a second reject touches nothing and records
    /// nothing, as a second retire does.
    #[tokio::test]
    async fn reject_records_once_and_stays_silent_when_already_rejected() {
        let jobs = Arc::new(crate::in_memory::InMemoryJobs::new());
        let reg = InMemoryWorkflows::for_fixture().with_packets(jobs.clone());
        let actor = test_actor();
        let d = reg
            .create_draft(seed_spec("repair"), &actor, Utc::now())
            .await
            .unwrap();
        let mut pinned = boss_core::job::Job::new(
            "repair",
            Subject::new("account", "acct-1"),
            "a candidate packet",
            "emp-1",
            boss_core::job::Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 10, 18).unwrap(),
        )
        .with_workflow_version(d.version);
        pinned.status = boss_core::job::JobStatus::Open;
        crate::port::JobsRepository::create_job(jobs.as_ref(), &pinned)
            .await
            .unwrap();

        reg.reject_draft("repair", d.version, &actor, Utc::now())
            .await
            .unwrap();
        reg.reject_draft("repair", d.version, &actor, Utc::now())
            .await
            .unwrap();

        let rejected: Vec<_> = reg
            .recorded_events()
            .into_iter()
            .filter(|e| e.kind == crate::events::WORKFLOW_DRAFT_REJECTED)
            .collect();
        assert_eq!(
            rejected.len(),
            1,
            "an idempotent reject must not record a second event"
        );
        assert_eq!(rejected[0].payload["kind"], "repair");
        assert_eq!(rejected[0].payload["version"], d.version);
        assert_eq!(rejected[0].payload["status"], "rejected");
    }

    #[tokio::test]
    async fn reconcile_records_published_per_touched_row_only() {
        let registry = InMemoryWorkflows::for_fixture();
        let actor = boss_core::actor::ActorId::Automation("bootstrap-reconciler".into());

        // Fresh insert → one event.
        registry
            .bootstrap_reconcile(
                &[reconcile_spec("workflow-design", "Design a Workflow")],
                &actor,
                Utc::now(),
            )
            .await
            .unwrap();
        assert_eq!(registry.recorded_events().len(), 1);

        // No drift → untouched row, no event.
        registry
            .bootstrap_reconcile(
                &[reconcile_spec("workflow-design", "Design a Workflow")],
                &actor,
                Utc::now(),
            )
            .await
            .unwrap();
        assert_eq!(
            registry.recorded_events().len(),
            1,
            "an unchanged reconcile row writes nothing and must record nothing"
        );

        // Drift → republish, one more event carrying the new version.
        registry
            .bootstrap_reconcile(
                &[reconcile_spec("workflow-design", "Renamed")],
                &actor,
                Utc::now(),
            )
            .await
            .unwrap();
        let events = registry.recorded_events();
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].kind, crate::events::WORKFLOW_PUBLISHED);
        assert_eq!(events[1].payload["version"], 2);
        assert_eq!(
            events[1].payload["_actor"],
            "automation:bootstrap-reconciler"
        );
    }
}

#[cfg(test)]
mod title_expansion_tests {
    use super::*;

    fn subject() -> Subject {
        Subject::new("custom", "disk-headroom")
    }

    #[test]
    fn metadata_tokens_resolve_in_step_titles() {
        // The bug this exists for: `maintenance-sweep` v1 shipped
        // `Inspect: {{ job.metadata.target }}` and rendered the mustache
        // verbatim, because the token alphabet is single-brace
        // `{metadata.<field>}` and nothing ever spoke mustache. A step
        // title reading like broken markup is worse than no
        // interpolation, since it is the sentence telling a human what
        // is being asked of them.
        let meta = serde_json::json!({ "target": "disk-headroom" });
        assert_eq!(
            expand_title("Inspect: {metadata.target}", &subject(), &meta),
            "Inspect: disk-headroom"
        );
    }

    #[test]
    fn subject_and_metadata_tokens_compose() {
        let meta = serde_json::json!({ "area": "infra" });
        assert_eq!(
            expand_title(
                "{subject.kind}/{subject.id} — {metadata.area}",
                &subject(),
                &meta
            ),
            "custom/disk-headroom — infra"
        );
    }

    #[test]
    fn numbers_and_bools_render_as_scalars() {
        let meta = serde_json::json!({ "commits_ahead": 34, "urgent": true });
        assert_eq!(
            expand_title(
                "Publish {metadata.commits_ahead} ({metadata.urgent})",
                &subject(),
                &meta
            ),
            "Publish 34 (true)"
        );
    }

    #[test]
    fn unknown_and_non_scalar_tokens_are_left_literal() {
        // Left visible on purpose, matching `{day…}` without an anchor:
        // a `{metadata.typo}` on screen is a bug report, whereas
        // blanking it renders "Inspect: " and reads as finished work.
        let meta = serde_json::json!({ "nested": { "a": 1 } });
        assert_eq!(
            expand_title("A {metadata.typo} B {metadata.nested}", &subject(), &meta),
            "A {metadata.typo} B {metadata.nested}"
        );
    }

    #[test]
    fn a_mustache_is_not_the_token_syntax_and_stays_literal() {
        // Guards the misreading directly: if someone reintroduces
        // `{{ job.metadata.x }}` in a registry row, this is what they
        // will get, and the test says so out loud rather than leaving
        // the next author to discover it in David's queue.
        let meta = serde_json::json!({ "target": "disk-headroom" });
        assert_eq!(
            expand_title("Inspect: {{ job.metadata.target }}", &subject(), &meta),
            "Inspect: {{ job.metadata.target }}"
        );
    }
}

#[cfg(test)]
mod done_flag_tests {
    use super::*;

    /// `protocol_conversion::cannot_fail` proves an inserted OR arm
    /// harmless by reading `steps.<slug>.done` as a bool or absent on
    /// every packet (3b0e241a). That is this context's shape, so it is
    /// pinned here, where the shape is written: whatever a row's status
    /// or metadata, its `done` is a JSON bool, and a step the packet
    /// does not carry has no entry at all.
    #[test]
    fn a_done_flag_is_a_bool_on_every_packet() {
        let spec = crate::seed_loader::load_workflows(platform_bundle_path())
            .expect("the platform bundle parses")
            .into_iter()
            .find(|w| w.kind == "backlog-item")
            .expect("backlog-item is in the platform bundle");
        let subject = Subject::new("custom", "x");
        let mut steps = materialize_steps(
            &spec,
            &subject,
            JobId::new(),
            &serde_json::json!({}),
            StepId::new,
        );
        let statuses = [
            StepStatus::Pending,
            StepStatus::Ready,
            StepStatus::Active,
            StepStatus::Completed,
            StepStatus::Skipped,
        ];
        for (i, step) in steps.iter_mut().enumerate() {
            step.status = statuses[i % statuses.len()];
            // A row whose own metadata claims a `done` cannot change it.
            step.metadata = serde_json::json!({ "done": "no" });
        }
        let dropped = steps.remove(1);
        let pairing = pair_steps(&spec, &steps);
        let ctx = build_context(&spec, &steps, &pairing, &subject, &serde_json::json!({}));
        let carried = ctx["steps"].as_object().expect("steps is an object");
        assert_eq!(carried.len(), steps.len());
        for (slug, entry) in carried {
            assert!(entry["done"].is_boolean(), "{slug}: {entry}");
        }
        let dropped_slug = dropped
            .spec_slug
            .expect("a materialized step names its slug");
        assert!(
            !carried.contains_key(&dropped_slug),
            "a step the packet does not carry ({dropped_slug}) has no entry"
        );
    }
}

#[cfg(test)]
mod frozen_job_tests {
    use super::*;

    /// The 32a4e70d shape: a live job gains a step (a per-question task
    /// the design-review protocol adds), its count no longer matches
    /// the spec, and from that moment no step can advance — including
    /// the terminal, so the job never closes and never leaves the
    /// reviewer's queue.
    #[test]
    fn an_added_step_freezes_the_job_and_is_detectable() {
        // The real ship-a-change protocol, read from the bundle file
        // that is its home since the Rust literal left on 2026-09-15.
        let spec = crate::seed_loader::load_workflows(platform_bundle_path())
            .expect("the platform bundle parses")
            .into_iter()
            .find(|w| w.kind == "ship-a-change")
            .expect("ship-a-change is in the platform bundle");
        let subject = Subject::new("custom", "x");
        let mut n = 0u32;
        let mut steps = materialize_steps(
            &spec,
            &subject,
            JobId::new(),
            &serde_json::json!({}),
            || {
                n += 1;
                StepId::new()
            },
        );
        assert!(
            !steps_diverged_from_spec(&spec, &steps),
            "a freshly materialized job matches its spec"
        );

        // Complete every spec step, then confirm evaluation still runs.
        let before = reevaluate(&spec, &mut steps, &subject, &serde_json::json!({}));
        let _ = before;

        // Now the protocol adds a step to the live job.
        let mut extra = steps[0].clone();
        extra.id = StepId::new();
        extra.title = "Q: a question captured as a step".into();
        extra.status = StepStatus::Completed;
        steps.push(extra);

        assert!(
            steps_diverged_from_spec(&spec, &steps),
            "an added step must be detectable — this is the frozen state"
        );
        let changed = reevaluate(&spec, &mut steps, &subject, &serde_json::json!({}));
        assert!(
            changed.is_empty(),
            "a diverged job advances nothing: reevaluate must refuse rather \
             than pair spec steps against misaligned job steps"
        );
    }
}
