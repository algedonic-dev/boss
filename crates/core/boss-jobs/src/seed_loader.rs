//! Tenant-authored Workflow seed loader.
//!
//! Tenants ship `[[workflow]]` rows in
//! `examples/<tenant>/seeds/workflows.toml`. This module parses
//! those files and returns `Vec<WorkflowSpec>` ready to consume by
//! the shape-driven sim, the boss-jobs-api bootstrap, or any test
//! that needs the tenant's Workflow list.
//!
//! Workflow v2 TOML shape — flat steps with predicates, no tiers:
//!
//! ```toml
//! [[workflow]]
//! kind = "morning-brew"
//! label = "Morning Brew"
//! category = "production"
//! subject_kinds = ["location"]
//! description = "..."
//!
//! [[workflow.step]]
//! title = "plan"                       # kebab-case slug, unique per kind
//! kind = "scheduling"                  # StepType
//! ready_when = "true"                  # predicate; "true" = trigger
//! title_template = "Plan today's brew — {subject.id}"
//! metadata_defaults = { recipes_planned = [] }
//!
//! [[workflow.step]]
//! title = "mash-in"
//! kind = "task"
//! ready_when = "steps.plan.done"       # references the slug above
//! title_template = "Mash in"
//! terminal = { outcome = "brewed" }    # optional; marks a terminal
//! sign_offs_required = []          # role codes; "@authority_role" resolves
//! audience = { role = "head-brewer" }  # who it is for, declared ONCE;
//!                                  # `authority_role` is its projection
//! claimable = true              # role queue, not a nomination
//! agent = { profile = "builder", model = "opus-5[1m]", budget_usd = 5, effort = "high" }
//!                                  # how an agent runs it; the prompt is `procedure`
//! metadata_defaults = { mash_temp_f = 152 }
//! ```
//!
//! The implicit step DAG is recovered from each `ready_when`'s
//! `steps.<slug>` references — there is no separate tier / edge
//! structure. The `platform_seed` defaults apply for everything the
//! TOML doesn't override (version=1, status=Active, owning_team=system).
//!
//! Every loaded bundle is run through
//! [`crate::workflow_lint::validate_all`] — the viability lint that
//! owns the structural concerns (≥1 trigger, ≥1 terminal, predicate
//! refs resolve, acyclic, reachable, fork coverage). The loader no
//! longer enforces any of that itself; its only job is TOML → spec.
//!
//! Tenants override `owning_team` to their tenant id. Pass `default_owner`
//! into [`load_workflows_with_owning_team`] to set it for every row.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::agent_spec::AgentSpec;
use crate::audience::Audience;
use crate::cadence::{CadenceRuleRow, CadenceRuleSpec};
use crate::delivery::{DeliveryPolicyRow, DeliveryPolicySpec};
use crate::registry::{StepSpec, Terminal, WorkflowSpec, WorkflowStatus};
use crate::station_queue::{DisciplineKey, StationPredicate, default_discipline};
use crate::stations::{StationCapability, StationKind, StationLens, StationSpec};
use crate::step_plugins::StepPluginSpec;

#[derive(Debug, thiserror::Error)]
pub enum SeedLoaderError {
    #[error("reading {0}: {1}")]
    Io(String, String),
    #[error("parsing {0}: {1}")]
    Parse(String, String),
    /// One or more Workflows in the loaded file failed
    /// [`crate::workflow_lint::validate_all`]. Surfaces seed-
    /// authoring bugs (bad enum literals, type mismatches,
    /// unviable predicate graphs, side-effect bindings without
    /// metadata defaults) in seconds at startup instead of half an
    /// hour into a sim run.
    #[error("seed lint failed in {file}:\n{}", failures.join("\n"))]
    LintFailed { file: String, failures: Vec<String> },
}

#[derive(Debug, Clone, Deserialize)]
struct WorkflowsFile {
    #[serde(rename = "workflow", default)]
    workflows: Vec<WorkflowToml>,
}

/// The key set is CLOSED, like every other bundle struct here
/// (`StationToml`, `StepPluginToml`, `CadenceRuleToml`,
/// `DeliveryPolicyToml`). It was open until 2026-09-19, and
/// `owning_team` is what that cost: 64 files declared it, serde
/// dropped it, and three platform files said `it` while every live row
/// said `platform` — a declaration that reads as fact and reaches no
/// mechanism (backlog a2358e7c). A typo'd `ready_when` had the same
/// silence available to it.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkflowToml {
    kind: String,
    label: String,
    category: String,
    subject_kinds: Vec<String>,
    #[serde(default)]
    description: Option<String>,
    /// Workflow-level display/routing hints (e.g.
    /// `metadata = { surfaces = ["hr"] }`). Mirrors the registry's
    /// `metadata` JSONB column; same `serde_json::Value` shape as a
    /// tenant could supply for `metadata_schema` / `entitlements`.
    #[serde(default)]
    metadata: serde_json::Value,
    /// JSON Schema over the JOB's metadata, mirroring the registry's
    /// `metadata_schema` column. Authorable because a protocol whose
    /// admission contract lives only in the live row is a protocol the
    /// tree cannot describe — `publish-request` is the worked case, and
    /// the bundle could not express it until 2026-09-10.
    #[serde(default)]
    metadata_schema: serde_json::Value,
    /// Policy hooks on the Workflow itself; mirrors the `entitlements`
    /// column. Same reason, same shape.
    #[serde(default)]
    entitlements: serde_json::Value,
    /// The team the row belongs to. The loader STAMPS `default_owner`
    /// — `platform` for the platform bundle, the tenant id for a
    /// tenant's — so the only thing a file may say here is that same
    /// value; anything else is a claim no publish could ever make true
    /// (which is why `the-live-protocols-are-the-authored-protocols`
    /// took this field off its comparison list). Carried so that a
    /// disagreement is REFUSED rather than dropped.
    #[serde(default)]
    owning_team: Option<String>,
    /// Inline step list — flat; the DAG is implicit in each step's
    /// `ready_when` predicate.
    #[serde(default, rename = "step")]
    steps: Vec<StepToml>,
}

/// Serde mirror of [`StepSpec`] for the v2 TOML row. Decoupled from
/// the domain struct so the TOML key set can diverge (e.g. `terminal`
/// arrives as an inline `{ outcome = "..." }` table) without leaking
/// serde attributes onto the registry type.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct StepToml {
    /// Stable kebab-case slug, unique within the Workflow. Referenced
    /// by other steps' `ready_when` predicates as `steps.<title>.…`.
    title: String,
    kind: String,
    /// Predicate over `(subject, job metadata, prior step states)`.
    /// `"true"` marks a trigger step that fires at Job open.
    ready_when: String,
    /// Optional terminal marker — `{ outcome = "..." }` in TOML.
    /// Reaching `Completed` on a terminal step closes the Job.
    #[serde(default)]
    terminal: Option<TerminalToml>,
    #[serde(default)]
    title_template: String,
    #[serde(default)]
    sign_offs_required: Vec<String>,
    /// A bundle may raise a step's assurance; omitted means "the
    /// StepType's floor", which is Session unless the kind says
    /// otherwise. Protocol data, so raising it is a Workflow edit.
    #[serde(default)]
    assurance_required: Option<boss_core::job::Assurance>,
    /// Spec-authored duration in hours — preferred by executors over
    /// the StepType kind's `typical_duration_hours`. Omitted means
    /// "the kind's typical duration". See `StepSpec::duration_hours`.
    #[serde(default)]
    duration_hours: Option<f64>,
    #[serde(default)]
    resources: Option<crate::resources::ResourceBill>,
    /// The labor / wall-clock split — see `StepSpec::labor_hours`.
    #[serde(default)]
    labor_hours: Option<f64>,
    #[serde(default)]
    wall_clock_hours: Option<f64>,
    #[serde(default)]
    fields: Vec<boss_core::job::StepField>,
    #[serde(default)]
    authority_role: Option<String>,
    /// Leave the step for its role to claim rather than
    /// nominating one holder. See `StepSpec::claimable`.
    #[serde(default)]
    claimable: Option<bool>,
    #[serde(default)]
    executor: Option<String>,
    /// Who is meant to move the step — `machine`, `agent` or `human`.
    /// See `StepSpec::executor_class` (backlog 9ca41c08).
    #[serde(default)]
    executor_class: Option<crate::registry::ExecutorClass>,
    /// Who the step is for, declared ONCE — `audience = { role = "x" }`
    /// / `{ individual = "id" }` / `{ department = "code" }` /
    /// `{ station = "name" }` (design f5ebd2e1, backlog 67a58840).
    /// Read as a raw TOML value here, not as [`Audience`], so that a
    /// shape outside the closed set is refused NAMING THE STEP
    /// ([`parse_audience`]) rather than a line number: protocol authors
    /// and the publish verb read by slug.
    #[serde(default)]
    audience: Option<toml::Value>,
    /// How an agent runs the step, declared ONCE — `agent = { profile,
    /// model, budget_usd, effort }` (design c87fb59b, backlog 028891cf).
    /// Raw here for the same reason `audience` is: a refusal names the
    /// step ([`parse_agent`]). The model and budget are the viability
    /// lint's to judge, which `parse_workflows` runs.
    #[serde(default)]
    agent: Option<toml::Value>,
    #[serde(default)]
    eligibility: Vec<crate::eligibility::Predicate>,
    #[serde(default)]
    metadata_defaults: serde_json::Value,
}

/// The one closed-set check on an authored audience, phrased for the
/// author: `step `triage`: audience unknown variant `team`, expected
/// one of ...`. The set itself is [`Audience`]'s serde derive — this
/// only adds the step's name to serde's own refusal.
fn parse_audience(
    step: &str,
    value: Option<toml::Value>,
    source: &str,
) -> Result<Option<Audience>, SeedLoaderError> {
    value
        .map(|v| {
            Audience::deserialize(v).map_err(|e| {
                SeedLoaderError::Parse(source.to_string(), format!("step `{step}`: audience {e}"))
            })
        })
        .transpose()
}

/// The shape check on an authored agent block, phrased for the author:
/// `step `build`: agent unknown variant `max`, expected one of `low`,
/// `medium`, `high``. The shape is [`AgentSpec`]'s serde derive — every
/// key required, unknown keys refused; this only adds the step's name.
fn parse_agent(
    step: &str,
    value: Option<toml::Value>,
    source: &str,
) -> Result<Option<AgentSpec>, SeedLoaderError> {
    value
        .map(|v| {
            AgentSpec::deserialize(v).map_err(|e| {
                SeedLoaderError::Parse(source.to_string(), format!("step `{step}`: agent {e}"))
            })
        })
        .transpose()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TerminalToml {
    outcome: String,
}

/// Load a Workflow bundle and materialize `WorkflowSpec`s. The bundle
/// is either one file (`examples/<tenant>/seeds/workflows.toml`) or a
/// DIRECTORY of kind files (`infra/platform/workflows/<kind>.toml`) —
/// see [`load_workflows_with_owning_team`] for the directory rules.
/// Owning team defaults to `"platform"` (matching `WorkflowSpec::platform_seed`).
pub fn load_workflows(path: impl AsRef<Path>) -> Result<Vec<WorkflowSpec>, SeedLoaderError> {
    load_workflows_with_owning_team(path, "platform")
}

/// Same as [`load_workflows`] but stamps every spec with
/// `owning_team = default_owner` (typically the tenant id, e.g.
/// `"brewery"`).
///
/// A DIRECTORY is a bundle too: every `*.toml` file in it, read in
/// filename order, each holding exactly ONE `[[workflow]]` whose
/// `kind` is the file's stem. The platform bundle is shaped this way
/// so that adding a protocol is dropping a file in — two cars adding
/// kinds touch no shared line (CLAUDE.md §9a; the same collapse
/// `infra/postgres/schema/` had). The one-kind-per-file rule is what
/// makes the listing the definition: `ls` answers "which kinds", and
/// a file named for a kind it does not hold is refused, not read.
/// Non-TOML files (a README) are ignored.
pub fn load_workflows_with_owning_team(
    path: impl AsRef<Path>,
    default_owner: &str,
) -> Result<Vec<WorkflowSpec>, SeedLoaderError> {
    let path_ref = path.as_ref();
    if path_ref.is_dir() {
        return load_workflow_dir(path_ref, default_owner);
    }
    load_workflow_file(path_ref, default_owner)
}

fn load_workflow_file(
    path: &Path,
    default_owner: &str,
) -> Result<Vec<WorkflowSpec>, SeedLoaderError> {
    let path_str = path.display().to_string();
    let text = std::fs::read_to_string(path)
        .map_err(|e| SeedLoaderError::Io(path_str.clone(), e.to_string()))?;
    parse_workflows(&text, default_owner, &path_str)
}

/// The kind files of a bundle directory, in the order the loader
/// reads them: every `*.toml` directly inside `dir`, sorted by file
/// name. An empty listing is an error — a bundle directory with no
/// kinds is a wrong path, not an empty bundle.
pub fn bundle_files(dir: &Path) -> Result<Vec<PathBuf>, SeedLoaderError> {
    let dir_str = dir.display().to_string();
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| SeedLoaderError::Io(dir_str.clone(), e.to_string()))?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("toml"))
        .collect();
    files.sort();
    if files.is_empty() {
        return Err(SeedLoaderError::Io(
            dir_str,
            "no *.toml kind files in the bundle directory".into(),
        ));
    }
    Ok(files)
}

/// The rule every bundle directory shares: one `<key>.toml` per row,
/// holding exactly one `[[<header>]]` whose `<key>` column is the
/// file's stem — so `ls` answers "which rows does a deployment seed",
/// and two cars adding rows touch no shared line. Written once here
/// (workflows, stations, step plugins, cadence rules and the delivery
/// policy all read it) rather than once per registry, which is how car
/// 3 of 393d3234 found it living three times.
pub(crate) fn load_bundle_dir<T>(
    dir: &Path,
    header: &str,
    key: &str,
    load_file: impl Fn(&Path) -> Result<Vec<T>, SeedLoaderError>,
    key_of: fn(&T) -> &str,
) -> Result<Vec<T>, SeedLoaderError> {
    load_bundle_dir_spelled(dir, header, key, load_file, key_of, str::to_owned)
}

/// [`load_bundle_dir`] for a registry whose key may carry a character a
/// file name cannot: `spell` turns the key into the stem its file must
/// have, one spelling per key, so the stem still answers "which row".
/// The pool bundle is the one caller (`:` spelled `+`, backlog
/// c3f7f0e4); every other bundle's key is its stem as written.
pub(crate) fn load_bundle_dir_spelled<T>(
    dir: &Path,
    header: &str,
    key: &str,
    load_file: impl Fn(&Path) -> Result<Vec<T>, SeedLoaderError>,
    key_of: fn(&T) -> &str,
    spell: fn(&str) -> String,
) -> Result<Vec<T>, SeedLoaderError> {
    let mut specs = Vec::new();
    for file in bundle_files(dir)? {
        let stem = file
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string();
        let loaded = load_file(&file)?;
        let keys: Vec<&str> = loaded.iter().map(key_of).collect();
        let spelled: Vec<String> = keys.iter().copied().map(spell).collect();
        if spelled != [stem.as_str()] {
            // Name the file spelling too when it differs from the key, so
            // a refusal says which stem would have loaded.
            let found = if spelled.iter().eq(keys.iter()) {
                format!("{keys:?}")
            } else {
                format!("{keys:?}, spelled {spelled:?} in a file name")
            };
            return Err(SeedLoaderError::Parse(
                file.display().to_string(),
                format!(
                    "a {header} file holds exactly one [[{header}]] named after the file \
                     (expected {key} `{stem}`, found {found})"
                ),
            ));
        }
        specs.extend(loaded);
    }
    Ok(specs)
}

fn load_workflow_dir(
    dir: &Path,
    default_owner: &str,
) -> Result<Vec<WorkflowSpec>, SeedLoaderError> {
    load_bundle_dir(
        dir,
        "workflow",
        "kind",
        |file| load_workflow_file(file, default_owner),
        |s| &s.kind,
    )
}

/// Parse TOML text directly. Useful for inline tests; the file
/// loader is a thin wrapper around this.
///
/// Loaded specs are run through [`crate::workflow_lint::validate_all`]
/// before being returned. Any lint failure (bad enum literal in
/// metadata_defaults, type mismatch, unviable predicate graph,
/// side-effect-bound step with empty defaults) fails the load with
/// [`SeedLoaderError::LintFailed`] — surfaces seed-authoring bugs at
/// startup instead of mid-sim.
pub fn parse_workflows(
    text: &str,
    default_owner: &str,
    source: &str,
) -> Result<Vec<WorkflowSpec>, SeedLoaderError> {
    let mut value: toml::Value = toml::from_str(text)
        .map_err(|e| SeedLoaderError::Parse(source.to_string(), e.to_string()))?;
    if let Some(workflows) = value
        .get_mut("workflow")
        .and_then(toml::Value::as_array_mut)
    {
        for (w, workflow) in workflows.iter_mut().enumerate() {
            if let Some(steps) = workflow.get_mut("step").and_then(toml::Value::as_array_mut) {
                for (s, step) in steps.iter_mut().enumerate() {
                    if let Some(resources) = step.get_mut("resources") {
                        for key in ["vcpu", "ram_gb", "disk_gb"] {
                            if let Some(amount) = resources.get_mut(key) {
                                crate::resources::toml_amount(
                                    amount,
                                    &format!("workflow[{w}].step[{s}].resources.{key}"),
                                )
                                .map_err(|e| SeedLoaderError::Parse(source.into(), e))?;
                            }
                        }
                    }
                }
            }
        }
    }
    let file: WorkflowsFile = value
        .try_into()
        .map_err(|e: toml::de::Error| SeedLoaderError::Parse(source.to_string(), e.to_string()))?;
    let specs: Vec<WorkflowSpec> = file
        .workflows
        .into_iter()
        .map(|jk| workflow_toml_to_spec(jk, default_owner, source))
        .collect::<Result<_, _>>()?;

    let registry = crate::step_registry::StepRegistry::v1();
    let lint_errs = crate::workflow_lint::validate_all(&specs, &registry);
    if !lint_errs.is_empty() {
        return Err(SeedLoaderError::LintFailed {
            file: source.to_string(),
            failures: lint_errs.iter().map(|e| format!("  {e}")).collect(),
        });
    }
    Ok(specs)
}

/// The declaration at one side of a platform workflow change. `owner`
/// is the station named in that source, before any registry resolution.
#[derive(Debug, PartialEq, Eq)]
pub struct AuthoredWorkflowVersion {
    pub path: String,
    pub kind: String,
    pub owner: String,
    pub content_sha256: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct AuthoredWorkflowChange {
    pub before: Option<AuthoredWorkflowVersion>,
    pub after: Option<AuthoredWorkflowVersion>,
}

#[derive(Debug, thiserror::Error)]
pub enum AuthoredWorkflowScopeError {
    #[error("parsing {0}: expected a platform workflow kind file")]
    InvalidPath(String),
    #[error("parsing {0}: expected one workflow matching the file's kind")]
    KindMismatch(String),
    #[error("parsing {0}: workflow has no explicit owner station")]
    InvalidOwner(String),
    #[error("parsing platform workflow scope: no changed workflow declaration")]
    NoChange,
    #[error(transparent)]
    InvalidDeclaration(#[from] SeedLoaderError),
}

/// Read the declarations on either side of one verified platform workflow
/// diff entry (design 52b65a31). The caller supplies the path and exact text
/// from the frozen base and head. An absent side means the diff established
/// an addition or removal. Unreadable source must remain unknown upstream.
/// This evidence needs the repository, commit and publication checks before
/// it can be used for readiness. In particular, an old declaration carries
/// its old owner even when the active registry has a different owner today.
pub fn platform_workflow_scope(
    before: Option<(&str, &str)>,
    after: Option<(&str, &str)>,
) -> Result<AuthoredWorkflowChange, AuthoredWorkflowScopeError> {
    let read = |(path, text): (&str, &str)| {
        use sha2::{Digest, Sha256};

        let expected = platform_workflow_kind(path)
            .ok_or_else(|| AuthoredWorkflowScopeError::InvalidPath(path.into()))?;
        let specs = parse_workflows(text, "platform", path)?;
        let spec = match specs.as_slice() {
            [spec] if spec.kind == expected => spec,
            _ => return Err(AuthoredWorkflowScopeError::KindMismatch(path.into())),
        };
        let owner = crate::station_tree::protocol_owner(spec)
            .filter(|owner| !owner.is_empty() && owner.trim() == *owner)
            .ok_or_else(|| AuthoredWorkflowScopeError::InvalidOwner(path.into()))?;
        Ok(AuthoredWorkflowVersion {
            path: path.into(),
            kind: spec.kind.clone(),
            owner: owner.into(),
            content_sha256: hex::encode(Sha256::digest(text.as_bytes())),
        })
    };
    let before = before.map(read).transpose()?;
    let after = after.map(read).transpose()?;
    if before == after {
        return Err(AuthoredWorkflowScopeError::NoChange);
    }
    Ok(AuthoredWorkflowChange { before, after })
}

pub(crate) fn platform_workflow_kind(path: &str) -> Option<&str> {
    path.strip_prefix("infra/platform/workflows/")
        .and_then(|name| name.strip_suffix(".toml"))
        .filter(|name| !name.is_empty() && !name.contains('/'))
}

fn workflow_toml_to_spec(
    toml: WorkflowToml,
    default_owner: &str,
    source: &str,
) -> Result<WorkflowSpec, SeedLoaderError> {
    // Flat steps map straight onto StepSpec — the viability lint
    // (run by parse_workflows) owns every structural concern, so the
    // loader is pure deserialization, plus ONE projection: a step's
    // `audience` is its single declaration of who it is for, and the
    // legacy `authority_role` key is written from it (`selectors_for`)
    // so every reader of the spec row keeps working unchanged
    // (f5ebd2e1 car 1, expand/contract). An `authority_role` the author
    // ALSO wrote is kept as written — agreeing is harmless, disagreeing
    // is the workflow lint's refusal, and overwriting it here would
    // hide exactly that.
    let steps: Vec<StepSpec> = toml
        .steps
        .into_iter()
        .map(|s| {
            let audience = parse_audience(&s.title, s.audience, source)?;
            let agent = parse_agent(&s.title, s.agent, source)?;
            let derived_role = audience
                .as_ref()
                .and_then(|a| crate::audience::selectors_for(a).authority_role);
            Ok(StepSpec {
                title: s.title,
                kind: s.kind,
                assurance_required: s.assurance_required,
                duration_hours: s.duration_hours,
                resources: s.resources,
                labor_hours: s.labor_hours,
                wall_clock_hours: s.wall_clock_hours,
                ready_when: s.ready_when,
                terminal: s.terminal.map(|t| Terminal { outcome: t.outcome }),
                title_template: s.title_template,
                sign_offs_required: s.sign_offs_required,
                fields: s.fields,
                authority_role: s.authority_role.or(derived_role),
                claimable: s.claimable,
                executor: s.executor,
                executor_class: s.executor_class,
                audience,
                agent,
                eligibility: s.eligibility,
                metadata_defaults: s.metadata_defaults,
            })
        })
        .collect::<Result<_, SeedLoaderError>>()?;

    let mut spec = WorkflowSpec::platform_seed(
        toml.kind,
        toml.label,
        toml.category,
        toml.subject_kinds,
        steps,
    );
    spec.description = toml.description;
    // An absent `metadata` key deserializes to `Value::Null` (serde's
    // default for `serde_json::Value`); keep the `platform_seed` `{}`
    // default in that case so the spec matches the column's
    // DEFAULT '{}' — the same `{}` that metadata_schema / entitlements
    // (never overwritten here) carry.
    if !toml.metadata.is_null() {
        spec.metadata = toml.metadata;
    }
    // Same null-means-default rule, for the same reason: these two
    // columns carry `{}` by default and an absent TOML key must not
    // turn that into a JSON null.
    if !toml.metadata_schema.is_null() {
        spec.metadata_schema = toml.metadata_schema;
    }
    if !toml.entitlements.is_null() {
        spec.entitlements = toml.entitlements;
    }
    // The stamp is the truth; the file's key may only agree with it.
    if let Some(claimed) = toml.owning_team.as_deref()
        && claimed != default_owner
    {
        return Err(SeedLoaderError::Parse(
            source.to_string(),
            format!(
                "workflow `{}`: owning_team is \"{claimed}\" but this bundle is loaded as \
                 \"{default_owner}\", which is what the row will carry — say \
                 \"{default_owner}\" or drop the key",
                spec.kind
            ),
        ));
    }
    spec.owning_team = default_owner.to_string();
    Ok(spec)
}

// ---------------------------------------------------------------------------
// Stations — the platform station bundle (infra/platform/stations/)
// ---------------------------------------------------------------------------

/// Serde mirror of [`StationSpec`] for a bundle row. Decoupled from
/// the registry type for the same reason [`StepToml`] is: the TOML
/// carries no `created_at` (that is when the deployment was built,
/// stamped by the seed's clock), and `discipline` may be omitted for
/// the ratified `priority, then age` default. Every other column is
/// named exactly as the `stations` table names it, so a reader can
/// hold the file beside `116-stations.sql` and see one row.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct StationToml {
    name: String,
    version: i32,
    /// The bundle declares what a FRESH deployment gets, and a fresh
    /// deployment gets active rows; `draft` and `retired` are live
    /// verbs (`POST /api/stations/{name}/retire`), not declarations.
    /// Carried rather than implied so the equality pin compares every
    /// column, and refused below when it is anything else.
    status: WorkflowStatus,
    title: String,
    kind: StationKind,
    /// An `equipment` row's automaton and bays (factory taxonomy M2);
    /// the viability gate below refuses either on any other kind.
    #[serde(default)]
    automaton: Option<String>,
    #[serde(default)]
    bays: Option<i32>,
    predicate: StationPredicate,
    #[serde(default = "default_discipline")]
    discipline: Vec<DisciplineKey>,
    #[serde(default)]
    terminal_window_days: Option<u32>,
    #[serde(default)]
    capability: Option<StationCapability>,
    #[serde(default)]
    rollup_parent: Option<String>,
    #[serde(default)]
    floor: Option<crate::stations::FloorPlacement>,
    /// The stations a packet goes to next (pass item 4 of design
    /// ccfe87ff); the seed judges each against the bundle's active rows.
    #[serde(default)]
    edges: Vec<String>,
    /// The station tree (T2 of design 4b27a65a, backlog 3f58c823): the
    /// row's stable id, the id of the station it stands in, its mode,
    /// seats and what it holds from its parent (its machines are the automation
    /// rows that name it, backlog 096a4354). The seed judges
    /// the tree they make across the bundle before any publish
    /// ([`crate::station_tree::validate_station_tree`]).
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    parent: Option<String>,
    #[serde(default)]
    mode: Option<crate::stations::StationMode>,
    #[serde(default)]
    admits_with: Option<String>,
    #[serde(default)]
    trust_boundary: Option<crate::stations::StationTrustBoundary>,
    #[serde(default)]
    capacity: Option<i32>,
    #[serde(default)]
    allocation: std::collections::BTreeMap<String, crate::resources::Quantity>,
    #[serde(default)]
    host_budgets: std::collections::BTreeMap<String, crate::stations::StationHostBudget>,
    /// The most it borrows of each pool from its parent (backlog 30c1efe8),
    /// read by the same exact-amount rule as `allocation`.
    #[serde(default)]
    borrow_limit: std::collections::BTreeMap<String, crate::resources::Quantity>,
    /// The constraint's bound on the work its feed holds at once, and the
    /// constraints a station's work feeds (backlog 277df300); the seed
    /// judges the names across the bundle before any publish
    /// ([`crate::stations::validate_station_feeds`]).
    #[serde(default)]
    feed_limit: Option<i32>,
    #[serde(default)]
    feeds: Vec<String>,
    /// The steps that record what crosses it (backlog 11fb5155); the seed
    /// judges them against the workflow bundle before any publish
    /// ([`crate::stations::validate_flow_mark_steps`]).
    #[serde(default)]
    flow: Option<crate::stations::StationFlowMarks>,
    /// How long work may stand still here before its floor says so
    /// (backlog f54fa212).
    #[serde(default)]
    still_bound: Option<crate::stations::StillBound>,
    /// How long an empty pull waits before its puller asks again, in
    /// minutes (design ecc45bb1 Q1, item 2ae53ee2).
    #[serde(default)]
    empty_recheck_minutes: Option<u32>,
    /// How long a gate request waits on a full host before it may move, in
    /// minutes (design ba7d80d1); a row that declares none moves nothing.
    #[serde(default)]
    gate_move_after_minutes: Option<u32>,
    /// The Design token code the station's rail draws, declared on the
    /// root and its departments and inherited below (design c4854fd4).
    #[serde(default)]
    line: Option<String>,
    /// Where the station stands on its parent's floor, `{x, y, w, h}` in
    /// floor units (backlog e3a927c3); the seed refuses a box that
    /// overlaps a sibling's before any publish.
    #[serde(default)]
    placement: Option<crate::stations::StationPlacement>,
    /// Read only to be REFUSED by name (backlog a1c0a0ff, design
    /// deba3000): the walk upstream is the parent station's page, derived
    /// from the tree, and a hand-typed route went dead when /system
    /// retired. `deny_unknown_fields` would refuse it too, but without
    /// saying where the link comes from instead.
    #[serde(default)]
    upstream: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    lens: Option<StationLens>,
    /// The nodes that may run this equipment station's bays, one row each
    /// (design f0a10a23 D1, backlog 739d417d). When a row declares any, its
    /// `bays` and `capacity` are DERIVED here as the sum of the hosts'
    /// bays and may not be typed beside them (David's rule of 2026-12-08,
    /// backlog 33fbff95: a hard-coded value becomes data). The hosts stay
    /// at this authoring boundary: the published row carries the derived
    /// count, so every reader of `bays` (the yard, the bay reservation,
    /// the cockpit) keeps reading the column it reads today, and no older
    /// reader meets a new field mid-rollout.
    #[serde(default)]
    gate_hosts: Vec<GateHostToml>,
}

/// One node's gate bays (design f0a10a23 D1). `claim` is the ONE claim a
/// gate on that node mounts: its workspaces and its warm seed (`seed/`)
/// both live on it, as they have on w-1 since 2026-09-30 (52ea56ac; the
/// separate `gate-seed` claim was retired 2026-10-10, backlog 1f13b894).
/// `disk` says whether the claim is the node's own gate drive or a
/// directory on scratch it shares with builds. What the bays hold of
/// the node is the row's `host:<node>` allocation, its one home (CLAUDE.md
/// §9a, review 160015ba F2): the host row does not restate it. Car 1
/// derives the count from `bays` and judges the rest's shape; the
/// launcher (car 2) and the runner (car 4) act on them.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct GateHostToml {
    node: String,
    claim: String,
    bays: i32,
    disk: GateHostDisk,
    /// A shared-scratch host's floor (design f0a10a23 D4, car 4): a gate
    /// there starts only while the claim's filesystem has at least
    /// `min_free_gb` GiB plus `keep_free_pct` percent of the disk free,
    /// so it cannot push the node into disk pressure and evict the
    /// builders it shares the disk with, nor below Longhorn's scheduling
    /// floor. The runner reads both from the Job's env
    /// (`GATE_HOST_MIN_FREE_GB`, `GATE_HOST_KEEP_FREE_PCT` in
    /// infra/gate-runner/run.sh) and holds no default of its own; this
    /// row is their one home (backlog 33fbff95). Required on a
    /// shared-scratch host, refused on a dedicated one, which nothing
    /// shares and gate.sh's own floor rules. The floor is read once, at
    /// a gate's start, before it writes: `min_free_gb` holds the node out
    /// of disk pressure only if it covers this host's bays times one
    /// gate's own growth on the disk (review 04c0bcca F5; the sizing rule
    /// beside `gate_scratch_floor` in run.sh).
    #[serde(default)]
    min_free_gb: Option<u32>,
    #[serde(default)]
    keep_free_pct: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum GateHostDisk {
    /// The node's own gate drive (w-1's Micron 9300 PRO).
    Dedicated,
    /// A directory on the node's scratch filesystem, shared with builds
    /// (w-4, David's option A of 2026-12-09).
    SharedScratch,
}

/// The bays a row's gate hosts add up to, or `None` when it declares
/// none. Refuses a typed `bays` or `capacity` beside the hosts (two homes
/// for one number), a node declared twice, a host with no bay, a host
/// with no claim, a shared-scratch host without its floor (or a floor on
/// a dedicated host), and a host whose node the row allocates nothing of.
fn derived_gate_bays(toml: &StationToml, source: &str) -> Result<Option<i32>, SeedLoaderError> {
    if toml.gate_hosts.is_empty() {
        return Ok(None);
    }
    let refuse = |why: String| {
        Err(SeedLoaderError::Parse(
            source.to_string(),
            format!("station `{}`: {why}", toml.name),
        ))
    };
    if toml.bays.is_some() || toml.capacity.is_some() {
        return refuse(
            "types `bays` or `capacity` beside its gate_hosts; both are derived as the sum \
             of the hosts' bays, so drop the typed count (design f0a10a23 D1, backlog 33fbff95)"
                .to_string(),
        );
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut total: i32 = 0;
    for host in &toml.gate_hosts {
        if !seen.insert(host.node.as_str()) {
            return refuse(format!(
                "declares gate host `{}` twice; a node's bays are one row",
                host.node
            ));
        }
        if host.bays < 1 {
            return refuse(format!(
                "gate host `{}` declares {} bays; a gate host holds at least one bay",
                host.node, host.bays
            ));
        }
        if host.claim.trim().is_empty() {
            return refuse(format!(
                "gate host `{}` names no claim; a bay runs on its node's gate claim",
                host.node
            ));
        }
        // The floor of a disk shared with builds (car 4): declared on the
        // row, both halves, or the runner would have nothing to read and
        // refuse every gate there; and only where something reads it.
        match host.disk {
            GateHostDisk::SharedScratch => {
                for (field, value) in [
                    ("min_free_gb", host.min_free_gb),
                    ("keep_free_pct", host.keep_free_pct),
                ] {
                    if value.is_none() {
                        return refuse(format!(
                            "gate host `{}` is shared-scratch and declares no `{field}`; a gate \
                             on a disk shared with builds starts only above min_free_gb plus \
                             keep_free_pct of the disk, read from this row (design f0a10a23 D4)",
                            host.node
                        ));
                    }
                }
                if let Some(pct) = host.keep_free_pct.filter(|p| *p >= 100) {
                    return refuse(format!(
                        "gate host `{}` declares keep_free_pct {pct}; a percent of the disk kept \
                         free is below 100, or no gate could ever start there",
                        host.node
                    ));
                }
            }
            GateHostDisk::Dedicated => {
                if host.min_free_gb.is_some() || host.keep_free_pct.is_some() {
                    return refuse(format!(
                        "gate host `{}` is dedicated and declares min_free_gb or keep_free_pct; \
                         those are a shared-scratch host's floor, and nothing reads them on a \
                         gate drive no build shares (gate.sh's own floor rules it)",
                        host.node
                    ));
                }
            }
        }
        // A bay runs on a share of its node, and that share's one home is
        // this row's `host:<node>` allocation (review 160015ba F2): a host
        // the row allocates nothing of has nothing to run on.
        let pool = format!("{}{}", crate::station_tree::HOST_POOL_PREFIX, host.node);
        let share = toml.allocation.get(&pool).map(|q| q.amount());
        if !matches!(share, Some(Ok(ref a)) if !a.is_zero()) {
            return refuse(format!(
                "gate host `{}` holds no share of its node: allocate `{pool}` on this row, \
                 the one home of what its bays hold (design f0a10a23 D1, CLAUDE.md 9a)",
                host.node
            ));
        }
        total = match total.checked_add(host.bays) {
            Some(t) => t,
            None => return refuse("gate hosts' bays overflow a count".to_string()),
        };
    }
    Ok(Some(total))
}

#[derive(Debug, Clone, Deserialize)]
struct StationsFile {
    #[serde(rename = "station", default)]
    stations: Vec<StationToml>,
}

/// Load the platform station bundle: a DIRECTORY of `<name>.toml`
/// files, each holding exactly one `[[station]]` whose `name` is the
/// file's stem — the same rules as [`load_workflows_with_owning_team`]
/// and for the same reason (adding a station is dropping a file in;
/// two cars touch no shared line). A single file is accepted too.
///
/// Since 2026-09-18 (backlog 393d3234, consolidation H4) this bundle
/// is where a platform station is DECLARED. Seven migrations were the
/// only home before; they stay as history, and migrations newer than
/// the cutover stamp in `infra/lint/migrations-declare-schema-only.sh`
/// may not insert one. `crate::station_seed::seed_stations` publishes
/// the bundle insert-if-missing by (name, version) at every start.
///
/// Every row is run through [`crate::station_lint::gate_active`] here
/// — the viability gate every API publish passes — so a malformed
/// bundle fails on the deployment that is booting, not on the first
/// lens that reads the row. `created_at` is stamped `now` by the
/// caller (the seed's clock) and is not part of the declaration.
pub fn load_stations(path: impl AsRef<Path>) -> Result<Vec<StationSpec>, SeedLoaderError> {
    let path_ref = path.as_ref();
    if !path_ref.is_dir() {
        return load_station_file(path_ref);
    }
    load_bundle_dir(path_ref, "station", "name", load_station_file, |s| &s.name)
}

fn load_station_file(path: &Path) -> Result<Vec<StationSpec>, SeedLoaderError> {
    let path_str = path.display().to_string();
    let text = std::fs::read_to_string(path)
        .map_err(|e| SeedLoaderError::Io(path_str.clone(), e.to_string()))?;
    parse_stations(&text, &path_str)
}

/// Parse TOML text directly — the file loader is a thin wrapper.
pub fn parse_stations(text: &str, source: &str) -> Result<Vec<StationSpec>, SeedLoaderError> {
    let mut value: toml::Value = toml::from_str(text)
        .map_err(|e| SeedLoaderError::Parse(source.to_string(), e.to_string()))?;
    // An allocation is an exact amount, and the TOML authoring boundary
    // alone accepts an integer literal for one — the same rule a pool's
    // capacity is read by (`crate::resources::toml_amount`); a float is
    // refused before anything can round it.
    if let Some(rows) = value.get_mut("station").and_then(toml::Value::as_array_mut) {
        for (i, row) in rows.iter_mut().enumerate() {
            for key in ["allocation", "borrow_limit"] {
                if let Some(table) = row.get_mut(key).and_then(toml::Value::as_table_mut) {
                    for (pool, amount) in table.iter_mut() {
                        crate::resources::toml_amount(
                            amount,
                            &format!("station[{i}].{key}.{pool}"),
                        )
                        .map_err(|e| SeedLoaderError::Parse(source.to_string(), e))?;
                    }
                }
            }
        }
    }
    let file: StationsFile = value
        .try_into()
        .map_err(|e: toml::de::Error| SeedLoaderError::Parse(source.to_string(), e.to_string()))?;
    let specs: Vec<StationSpec> = file
        .stations
        .into_iter()
        .map(|s| station_toml_to_spec(s, source))
        .collect::<Result<_, _>>()?;
    let failures: Vec<String> = specs
        .iter()
        .filter_map(|spec| {
            crate::station_lint::gate_active(spec)
                .err()
                .map(|problems| {
                    problems
                        .iter()
                        .map(|p| format!("  {p}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
        })
        .collect();
    if !failures.is_empty() {
        return Err(SeedLoaderError::LintFailed {
            file: source.to_string(),
            failures,
        });
    }
    Ok(specs)
}

fn station_toml_to_spec(toml: StationToml, source: &str) -> Result<StationSpec, SeedLoaderError> {
    if toml.status != WorkflowStatus::Active {
        return Err(SeedLoaderError::Parse(
            source.to_string(),
            format!(
                "station `{}` declares status `{}`; a bundle row is what a fresh \
                 deployment gets, and that is an active row — retiring is a live verb",
                toml.name,
                toml.status.as_str()
            ),
        ));
    }
    if toml.version < 1 {
        return Err(SeedLoaderError::Parse(
            source.to_string(),
            format!(
                "station `{}` declares version {}; versions start at 1",
                toml.name, toml.version
            ),
        ));
    }
    if toml.upstream.is_some() {
        return Err(SeedLoaderError::Parse(
            source.to_string(),
            format!(
                "station `{}` declares an upstream; a station's walk upstream is its \
                 parent station's page, derived from the tree, so drop [station.upstream] \
                 and set `parent` (backlog a1c0a0ff)",
                toml.name
            ),
        ));
    }
    let derived = derived_gate_bays(&toml, source)?;
    Ok(StationSpec {
        name: toml.name,
        version: toml.version,
        status: toml.status,
        title: toml.title,
        kind: toml.kind,
        automaton: toml.automaton,
        bays: derived.or(toml.bays),
        predicate: toml.predicate,
        discipline: toml.discipline,
        terminal_window_days: toml.terminal_window_days,
        capability: toml.capability,
        rollup_parent: toml.rollup_parent,
        floor: toml.floor,
        edges: toml.edges,
        id: toml.id,
        parent: toml.parent,
        mode: toml.mode,
        admits_with: toml.admits_with,
        trust_boundary: toml.trust_boundary,
        capacity: derived.or(toml.capacity),
        allocation: toml.allocation,
        host_budgets: toml.host_budgets,
        borrow_limit: toml.borrow_limit,
        feed_limit: toml.feed_limit,
        feeds: toml.feeds,
        flow: toml.flow,
        still_bound: toml.still_bound,
        empty_recheck_minutes: toml.empty_recheck_minutes,
        gate_move_after_minutes: toml.gate_move_after_minutes,
        line: toml.line,
        placement: toml.placement,
        lens: toml.lens,
        // Not a declaration: the seed stamps its own clock reading on
        // the row it writes, and the equality pin excludes the column.
        // The epoch here is a sentinel nothing reads before the seed
        // overwrites it — never `Utc::now()` in a loader
        // (infra/lint/no-wallclock.sh).
        created_at: chrono::DateTime::<chrono::Utc>::UNIX_EPOCH,
    })
}

// ---------------------------------------------------------------------------
// Step plugins — the platform step-plugin bundle (infra/platform/step-plugins/)
// ---------------------------------------------------------------------------

/// Serde mirror of [`StepPluginSpec`] for a bundle row. Every column
/// of `step_plugins` (03-jobs.sql) but two: `created_at`, which the
/// seed's clock stamps, and `authoring_job_id`, which is the packet an
/// operator authored a row FROM — a bundle row is authored in the
/// tree, so it has none. `metadata_schema` is the JSON Schema as a
/// TOML table, which reads as the same object.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct StepPluginToml {
    kind: String,
    version: i32,
    /// Carried rather than implied for the same reason a station's is:
    /// the equality pin compares every column, and anything but
    /// `active` is refused below.
    status: WorkflowStatus,
    label: String,
    #[serde(default)]
    description: Option<String>,
    category: String,
    metadata_schema: serde_json::Value,
    frontend_url: String,
    owning_team: String,
}

#[derive(Debug, Clone, Deserialize)]
struct StepPluginsFile {
    #[serde(rename = "step_plugin", default)]
    step_plugins: Vec<StepPluginToml>,
}

/// Load the platform step-plugin bundle: a DIRECTORY of `<kind>.toml`
/// files, each holding exactly one `[[step_plugin]]` whose `kind` is
/// the file's stem — the same rules as [`load_stations`], for the same
/// reason. A single file is accepted too.
///
/// Since 2026-09-18 (backlog 393d3234, consolidation H4, car 2) this
/// bundle is where a step plugin's ROW is declared; the JS it names
/// stays under `infra/step-plugins/`. Seven migrations were the only
/// home before; they stay as history, and migrations newer than the
/// cutover stamp in `infra/lint/migrations-declare-schema-only.sh` may
/// not insert one. `crate::step_plugin_seed::seed_step_plugins`
/// publishes the bundle insert-if-missing by (kind, version) at every
/// start.
pub fn load_step_plugins(path: impl AsRef<Path>) -> Result<Vec<StepPluginSpec>, SeedLoaderError> {
    let path_ref = path.as_ref();
    if !path_ref.is_dir() {
        return load_step_plugin_file(path_ref);
    }
    load_bundle_dir(
        path_ref,
        "step_plugin",
        "kind",
        load_step_plugin_file,
        |s| &s.kind,
    )
}

fn load_step_plugin_file(path: &Path) -> Result<Vec<StepPluginSpec>, SeedLoaderError> {
    let path_str = path.display().to_string();
    let text = std::fs::read_to_string(path)
        .map_err(|e| SeedLoaderError::Io(path_str.clone(), e.to_string()))?;
    parse_step_plugins(&text, &path_str)
}

/// Parse TOML text directly — the file loader is a thin wrapper.
pub fn parse_step_plugins(
    text: &str,
    source: &str,
) -> Result<Vec<StepPluginSpec>, SeedLoaderError> {
    let file: StepPluginsFile = toml::from_str(text)
        .map_err(|e| SeedLoaderError::Parse(source.to_string(), e.to_string()))?;
    file.step_plugins
        .into_iter()
        .map(|s| step_plugin_toml_to_spec(s, source))
        .collect()
}

fn step_plugin_toml_to_spec(
    toml: StepPluginToml,
    source: &str,
) -> Result<StepPluginSpec, SeedLoaderError> {
    if toml.status != WorkflowStatus::Active {
        return Err(SeedLoaderError::Parse(
            source.to_string(),
            format!(
                "step plugin `{}` declares status `{}`; a bundle row is what a fresh \
                 deployment gets, and that is an active row — retiring is a live verb",
                toml.kind,
                toml.status.as_str()
            ),
        ));
    }
    if toml.version < 1 {
        return Err(SeedLoaderError::Parse(
            source.to_string(),
            format!(
                "step plugin `{}` declares version {}; versions start at 1",
                toml.kind, toml.version
            ),
        ));
    }
    Ok(StepPluginSpec {
        kind: toml.kind,
        version: toml.version,
        status: toml.status,
        label: toml.label,
        description: toml.description,
        category: toml.category,
        metadata_schema: toml.metadata_schema,
        frontend_url: toml.frontend_url,
        owning_team: toml.owning_team,
        authoring_job_id: None,
        // Not a declaration — see `station_toml_to_spec`.
        created_at: chrono::DateTime::<chrono::Utc>::UNIX_EPOCH,
    })
}

// ---------------------------------------------------------------------------
// Cadence rules — the platform cadence bundle (infra/platform/cadence/)
// ---------------------------------------------------------------------------

/// Serde mirror of [`CadenceRuleSpec`] for a bundle row: every column
/// of `cadence_rules` (114-cadence-rules.sql, widened by 202608282135)
/// but `created_at`, which the seed's clock stamps. A basis's unused
/// columns are simply absent from the file — TOML has no null — and
/// read as NULL, which is what the table's per-basis CHECK requires of
/// them. `anchor_date` is a `"YYYY-MM-DD"` string, not a TOML date,
/// because the row's `NaiveDate` reads a string and a TOML date is a
/// different serde shape.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct CadenceRuleToml {
    name: String,
    version: i32,
    /// Carried rather than implied for the same reason a station's is:
    /// the equality pin compares every column, and anything but
    /// `active` is refused below.
    status: WorkflowStatus,
    verb: String,
    basis: String,
    #[serde(default)]
    every_minutes: Option<i32>,
    #[serde(default)]
    at_times: Option<serde_json::Value>,
    #[serde(default)]
    min_dock_depth: Option<i32>,
    #[serde(default)]
    cooldown_minutes: Option<i32>,
    #[serde(default)]
    cadence: Option<String>,
    #[serde(default)]
    anchor_date: Option<chrono::NaiveDate>,
    #[serde(default)]
    business_calendar: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct CadenceRulesFile {
    #[serde(rename = "cadence_rule", default)]
    cadence_rules: Vec<CadenceRuleToml>,
}

/// Load the platform cadence bundle: a DIRECTORY of `<name>.toml`
/// files, each holding exactly one `[[cadence_rule]]` whose `name` is
/// the file's stem — the same rules as [`load_stations`], for the same
/// reason. A single file is accepted too.
///
/// Since 2026-09-18 (backlog 393d3234, consolidation H4, car 3) this
/// bundle is where a cadence rule is DECLARED — the baseline a fresh
/// deployment gets. Nine migrations were the only home before; they
/// stay as history, and migrations newer than the cutover stamp in
/// `infra/lint/migrations-declare-schema-only.sh` may not insert one.
/// `crate::cadence_seed::seed_cadence_rules` publishes the bundle
/// insert-if-missing by (name, version) at every start; the live table
/// stays editable, and a live row ahead of its file is reported, not
/// refused.
pub fn load_cadence_rules(path: impl AsRef<Path>) -> Result<Vec<CadenceRuleSpec>, SeedLoaderError> {
    let path_ref = path.as_ref();
    if !path_ref.is_dir() {
        return load_cadence_file(path_ref);
    }
    load_bundle_dir(path_ref, "cadence_rule", "name", load_cadence_file, |s| {
        s.name()
    })
}

fn load_cadence_file(path: &Path) -> Result<Vec<CadenceRuleSpec>, SeedLoaderError> {
    let path_str = path.display().to_string();
    let text = std::fs::read_to_string(path)
        .map_err(|e| SeedLoaderError::Io(path_str.clone(), e.to_string()))?;
    parse_cadence_rules(&text, &path_str)
}

/// Parse TOML text directly — the file loader is a thin wrapper.
pub fn parse_cadence_rules(
    text: &str,
    source: &str,
) -> Result<Vec<CadenceRuleSpec>, SeedLoaderError> {
    let file: CadenceRulesFile = toml::from_str(text)
        .map_err(|e| SeedLoaderError::Parse(source.to_string(), e.to_string()))?;
    file.cadence_rules
        .into_iter()
        .map(|r| cadence_toml_to_spec(r, source))
        .collect()
}

fn cadence_toml_to_spec(
    toml: CadenceRuleToml,
    source: &str,
) -> Result<CadenceRuleSpec, SeedLoaderError> {
    if toml.status != WorkflowStatus::Active {
        return Err(SeedLoaderError::Parse(
            source.to_string(),
            format!(
                "cadence rule `{}` declares status `{}`; a bundle row is what a fresh \
                 deployment gets, and that is an active row — retiring is a live verb",
                toml.name,
                toml.status.as_str()
            ),
        ));
    }
    if toml.version < 1 {
        return Err(SeedLoaderError::Parse(
            source.to_string(),
            format!(
                "cadence rule `{}` declares version {}; versions start at 1",
                toml.name, toml.version
            ),
        ));
    }
    Ok(CadenceRuleSpec {
        version: toml.version,
        status: toml.status,
        row: CadenceRuleRow {
            name: toml.name,
            verb: toml.verb,
            basis: toml.basis,
            every_minutes: toml.every_minutes,
            at_times: toml.at_times,
            min_dock_depth: toml.min_dock_depth,
            cooldown_minutes: toml.cooldown_minutes,
            cadence: toml.cadence,
            anchor_date: toml.anchor_date,
            business_calendar: toml.business_calendar,
        },
        // Not a declaration — see `station_toml_to_spec`.
        created_at: chrono::DateTime::<chrono::Utc>::UNIX_EPOCH,
    })
}

// ---------------------------------------------------------------------------
// Delivery policy — the platform delivery-policy bundle
// (infra/platform/delivery-policy/)
// ---------------------------------------------------------------------------

/// Serde mirror of [`DeliveryPolicySpec`] for a bundle row: every
/// column of `delivery_policy` (202608242117, widened by 202609030800
/// and 202609031000, narrowed by 20260918102236) but `created_at`,
/// which the seed's clock stamps. Every budget is REQUIRED — the table
/// has no default a bundle row may lean on — and a column the table
/// no longer has (`consist_excluded_lints`, dropped by H9) is refused
/// rather than ignored.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeliveryPolicyToml {
    name: String,
    version: i32,
    /// Carried rather than implied for the same reason a station's is:
    /// the equality pin compares every column, and anything but
    /// `active` is refused below.
    status: WorkflowStatus,
    max_red_trains: i32,
    stall_hours: i32,
    consist_budget_secs: i32,
    consist_output_budget: i32,
    consist_files_named: i32,
    skip_reason_file_budget: i32,
    blip_cause_budget: i32,
    ci_host_floor_gb: i32,
    #[serde(default = "crate::delivery::legacy_gate_queue_owner")]
    gate_queue_owner: String,
    #[serde(default)]
    channels: serde_json::Value,
    #[serde(default = "crate::delivery::default_car_gate_age_bound_mins")]
    car_gate_age_bound_mins: i32,
    #[serde(default = "crate::delivery::default_held_review_bound")]
    held_review_bound: i32,
    #[serde(default = "crate::delivery::default_gate_queue_floor")]
    gate_queue_floor: i32,
}

#[derive(Debug, Clone, Deserialize)]
struct DeliveryPoliciesFile {
    #[serde(rename = "delivery_policy", default)]
    delivery_policies: Vec<DeliveryPolicyToml>,
}

/// Load the platform delivery-policy bundle: a DIRECTORY of
/// `<name>.toml` files, each holding exactly one `[[delivery_policy]]`
/// whose `name` is the file's stem — the same rules as
/// [`load_stations`], for the same reason. A single file is accepted
/// too.
///
/// Since 2026-09-18 (backlog 393d3234, consolidation H4, car 4) this
/// bundle is where the delivery policy is DECLARED — the row a fresh
/// deployment gets. Two migrations were the only home before; they
/// stay as history, and migrations newer than the cutover stamp in
/// `infra/lint/migrations-declare-schema-only.sh` may not insert one.
/// `crate::delivery_policy_seed::seed_delivery_policies` publishes the
/// bundle insert-if-missing by (name, version) at every start; a
/// version bump here is the edit path.
pub fn load_delivery_policies(
    path: impl AsRef<Path>,
) -> Result<Vec<DeliveryPolicySpec>, SeedLoaderError> {
    let path_ref = path.as_ref();
    if !path_ref.is_dir() {
        return load_delivery_policy_file(path_ref);
    }
    load_bundle_dir(
        path_ref,
        "delivery_policy",
        "name",
        load_delivery_policy_file,
        |s| s.name(),
    )
}

fn load_delivery_policy_file(path: &Path) -> Result<Vec<DeliveryPolicySpec>, SeedLoaderError> {
    let path_str = path.display().to_string();
    let text = std::fs::read_to_string(path)
        .map_err(|e| SeedLoaderError::Io(path_str.clone(), e.to_string()))?;
    parse_delivery_policies(&text, &path_str)
}

/// Parse TOML text directly — the file loader is a thin wrapper.
pub fn parse_delivery_policies(
    text: &str,
    source: &str,
) -> Result<Vec<DeliveryPolicySpec>, SeedLoaderError> {
    let file: DeliveryPoliciesFile = toml::from_str(text)
        .map_err(|e| SeedLoaderError::Parse(source.to_string(), e.to_string()))?;
    file.delivery_policies
        .into_iter()
        .map(|r| delivery_policy_toml_to_spec(r, source))
        .collect()
}

fn delivery_policy_toml_to_spec(
    toml: DeliveryPolicyToml,
    source: &str,
) -> Result<DeliveryPolicySpec, SeedLoaderError> {
    if toml.status != WorkflowStatus::Active {
        return Err(SeedLoaderError::Parse(
            source.to_string(),
            format!(
                "delivery policy `{}` declares status `{}`; a bundle row is what a fresh \
                 deployment gets, and that is an active row — retiring is a live verb",
                toml.name,
                toml.status.as_str()
            ),
        ));
    }
    if toml.version < 1 {
        return Err(SeedLoaderError::Parse(
            source.to_string(),
            format!(
                "delivery policy `{}` declares version {}; versions start at 1",
                toml.name, toml.version
            ),
        ));
    }
    Ok(DeliveryPolicySpec {
        status: toml.status,
        row: DeliveryPolicyRow {
            name: toml.name,
            version: toml.version,
            max_red_trains: toml.max_red_trains,
            stall_hours: toml.stall_hours,
            consist_budget_secs: toml.consist_budget_secs,
            consist_output_budget: toml.consist_output_budget,
            consist_files_named: toml.consist_files_named,
            skip_reason_file_budget: toml.skip_reason_file_budget,
            blip_cause_budget: toml.blip_cause_budget,
            ci_host_floor_gb: toml.ci_host_floor_gb,
            gate_queue_owner: toml.gate_queue_owner,
            channels: toml.channels,
            car_gate_age_bound_mins: toml.car_gate_age_bound_mins,
            held_review_bound: toml.held_review_bound,
            gate_queue_floor: toml.gate_queue_floor,
        },
        // Not a declaration — see `station_toml_to_spec`.
        created_at: chrono::DateTime::<chrono::Utc>::UNIX_EPOCH,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_delivery_policy_retains_its_channel_evidence_contract() {
        let bundle = std::fs::read_to_string(
            std::path::Path::new(crate::delivery_policy_seed::platform_delivery_policy_path())
                .join("train-conductor.toml"),
        )
        .unwrap();
        let parsed = parse_delivery_policies(&bundle, "test frozen channel policy")
            .expect("a channel contract is registry data");
        let wire = serde_json::to_value(&parsed[0]).unwrap();
        assert_eq!(wire["channels"]["rules"][0]["evidence"], "forge_blob");
        assert_eq!(wire["channels"]["schema"], 1);
    }

    #[test]
    fn parses_minimal_jobkind() {
        let text = r#"
[[workflow]]
kind = "test-job"
label = "Test Job"
category = "production"
subject_kinds = ["location"]

[[workflow.step]]
title = "start"
kind = "task"
ready_when = "true"
title_template = "Step one"

[[workflow.step]]
title = "finish"
kind = "task"
ready_when = "steps.start.done"
title_template = "Step two"
terminal = { outcome = "done" }
"#;
        let specs = parse_workflows(text, "platform", "<test>").unwrap();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].kind, "test-job");
        assert_eq!(specs[0].label, "Test Job");
        assert_eq!(specs[0].steps.len(), 2);
        assert_eq!(specs[0].steps[0].title, "start");
        assert_eq!(specs[0].steps[0].ready_when, "true");
        assert_eq!(specs[0].steps[1].title, "finish");
        assert_eq!(
            specs[0].steps[1]
                .terminal
                .as_ref()
                .map(|t| t.outcome.as_str()),
            Some("done")
        );
    }

    #[test]
    fn parses_a_diamond_of_steps() {
        // start → {left, right} → join(terminal). A viable diamond:
        // the DAG is implicit in the `steps.<slug>.done` references,
        // no tier / edge structure in sight.
        let text = r#"
[[workflow]]
kind = "diamond"
label = "Diamond"
category = "production"
subject_kinds = ["account"]

[[workflow.step]]
title = "start"
kind = "task"
ready_when = "true"
title_template = "Trigger"

[[workflow.step]]
title = "left"
kind = "task"
ready_when = "steps.start.done"
title_template = "Left"

[[workflow.step]]
title = "right"
kind = "task"
ready_when = "steps.start.done"
title_template = "Right"

[[workflow.step]]
title = "join"
kind = "task"
ready_when = "steps.left.done AND steps.right.done"
title_template = "Join"
terminal = { outcome = "done" }
"#;
        let specs = parse_workflows(text, "platform", "<test>").unwrap();
        assert_eq!(specs[0].steps.len(), 4);
        let titles: Vec<&str> = specs[0].steps.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, vec!["start", "left", "right", "join"]);
    }

    #[test]
    fn carries_step_metadata_through() {
        let text = r#"
[[workflow]]
kind = "with-metadata"
label = "With Metadata"
category = "production"
subject_kinds = ["location"]

[[workflow.step]]
title = "trigger"
kind = "task"
ready_when = "true"
title_template = "Open"

[[workflow.step]]
title = "mash-in"
kind = "task"
ready_when = "steps.trigger.done"
title_template = "Mash in"
sign_offs_required = ["head-brewer"]
authority_role = "head-brewer"
metadata_defaults = { mash_temp_f = 152, mash_minutes = 60 }
terminal = { outcome = "brewed" }
"#;
        let specs = parse_workflows(text, "brewery", "<test>").unwrap();
        let step = &specs[0].steps[1];
        assert_eq!(step.kind, "task");
        assert_eq!(step.title, "mash-in");
        assert_eq!(step.authority_role.as_deref(), Some("head-brewer"));
        assert_eq!(step.metadata_defaults["mash_temp_f"], 152);
        assert_eq!(step.metadata_defaults["mash_minutes"], 60);
        assert_eq!(specs[0].owning_team, "brewery");
    }

    /// A step declares its audience ONCE in TOML (f5ebd2e1 car 1,
    /// 67a58840): `audience = { role = "..." }` is the declaration, and
    /// the loader writes the legacy `authority_role` as its PROJECTION
    /// so every reader of the spec row — the editor, the projected
    /// stations, the owner fallback — keeps working unchanged.
    #[test]
    fn a_step_declares_its_audience_and_the_loader_projects_the_legacy_key() {
        let text = r#"
[[workflow]]
kind = "with-audience"
label = "With audience"
category = "platform"
subject_kinds = ["custom"]

[[workflow.step]]
title = "filed"
kind = "task"
ready_when = "true"
title_template = "Open"

[[workflow.step]]
title = "triage"
kind = "task"
ready_when = "steps.filed.done"
title_template = "Triage"
audience = { role = "platform-admin" }

[[workflow.step]]
title = "decide"
kind = "task"
ready_when = "steps.triage.done"
title_template = "Decide"
audience = { individual = "emp-david" }
terminal = { outcome = "done" }
"#;
        let specs = parse_workflows(text, "platform", "<test>").unwrap();
        let triage = &specs[0].steps[1];
        assert_eq!(
            triage.audience,
            Some(crate::audience::Audience::Role("platform-admin".into()))
        );
        assert_eq!(
            triage.authority_role.as_deref(),
            Some("platform-admin"),
            "the legacy key is the projection of the one declaration"
        );
        let decide = &specs[0].steps[2];
        assert_eq!(
            decide.audience,
            Some(crate::audience::Audience::Individual("emp-david".into()))
        );
        assert_eq!(decide.authority_role, None);
    }

    /// The set of shapes is CLOSED, and the refusal names the STEP —
    /// a serde error naming a line number is the same fact, but a
    /// protocol author reads by slug (the publish verb prints this).
    #[test]
    fn an_unknown_audience_shape_is_refused_naming_the_step() {
        let text = r#"
[[workflow]]
kind = "bad-audience"
label = "Bad audience"
category = "platform"
subject_kinds = ["custom"]

[[workflow.step]]
title = "filed"
kind = "task"
ready_when = "true"
title_template = "Open"

[[workflow.step]]
title = "triage"
kind = "task"
ready_when = "steps.filed.done"
title_template = "Triage"
audience = { team = "it" }
terminal = { outcome = "done" }
"#;
        let err = parse_workflows(text, "platform", "<test>")
            .unwrap_err()
            .to_string();
        assert!(err.contains("step `triage`"), "{err}");
        assert!(err.contains("audience"), "{err}");
        assert!(err.contains("unknown variant `team`"), "{err}");
    }

    /// A step declares how an agent runs it ONCE in TOML (c87fb59b car
    /// 1, 028891cf): `agent = { profile, model, budget_usd, effort }`
    /// lands on `StepSpec::agent` typed, an integer budget reads as the
    /// number it is, and a step without the block carries `None`.
    #[test]
    fn a_step_declares_its_agent_block_and_the_loader_types_it() {
        let text = r#"
[[workflow]]
kind = "with-agent"
label = "With agent"
category = "platform"
subject_kinds = ["custom"]

[[workflow.step]]
title = "filed"
kind = "task"
ready_when = "true"
title_template = "Open"

[[workflow.step]]
title = "build"
kind = "task"
ready_when = "steps.filed.done"
title_template = "Build"
audience = { role = "platform-admin" }
agent = { profile = "builder", model = "opus-5[1m]", budget_usd = 5, effort = "high" }
metadata_defaults = { procedure = "Build it." }
terminal = { outcome = "done" }
"#;
        let specs = parse_workflows(text, "platform", "<test>").unwrap();
        assert_eq!(specs[0].steps[0].agent, None);
        assert_eq!(
            specs[0].steps[1].agent,
            Some(crate::agent_spec::AgentSpec {
                executor_provenance: Default::default(),
                profile: "builder".into(),
                model: "opus-5[1m]".into(),
                budget_usd: 5.0,
                effort: crate::agent_spec::Effort::High,
            })
        );
    }

    /// The refusals name the STEP, like an audience's: an effort
    /// outside the closed set at parse, an unpriced model or a
    /// negative budget from the viability lint the loader runs.
    #[test]
    fn a_bad_agent_block_is_refused_naming_the_step() {
        let with = |agent: &str| {
            format!(
                r#"
[[workflow]]
kind = "bad-agent"
label = "Bad agent"
category = "platform"
subject_kinds = ["custom"]

[[workflow.step]]
title = "filed"
kind = "task"
ready_when = "true"
title_template = "Open"

[[workflow.step]]
title = "build"
kind = "task"
ready_when = "steps.filed.done"
title_template = "Build"
agent = {agent}
terminal = {{ outcome = "done" }}
"#
            )
        };
        let err = |agent: &str| {
            parse_workflows(&with(agent), "platform", "<test>")
                .unwrap_err()
                .to_string()
        };

        let e =
            err(r#"{ profile = "builder", model = "opus-5[1m]", budget_usd = 5, effort = "max" }"#);
        assert!(e.contains("step `build`"), "{e}");
        assert!(e.contains("agent"), "{e}");
        assert!(e.contains("unknown variant `max`"), "{e}");

        let e =
            err(r#"{ profile = "builder", model = "nope-9", budget_usd = 5, effort = "high" }"#);
        assert!(e.contains("step `build`"), "{e}");
        assert!(e.contains("`nope-9`"), "{e}");
        assert!(e.contains("opus-5[1m]"), "names the priced models: {e}");

        let e = err(
            r#"{ profile = "builder", model = "opus-5[1m]", budget_usd = -1, effort = "high" }"#,
        );
        assert!(e.contains("step `build`"), "{e}");
        assert!(e.contains("budget_usd"), "{e}");

        let e = err(r#"{ profile = "builder", model = "opus-5[1m]", effort = "high" }"#);
        assert!(e.contains("step `build`"), "{e}");
        assert!(e.contains("budget_usd"), "a missing key is named: {e}");
    }

    /// Declaring both, disagreeing, is the two-declarations defect
    /// this design ends — refused at load, the same way the publish
    /// lint refuses it for a JSON-authored spec.
    #[test]
    fn an_audience_that_disagrees_with_the_legacy_key_is_refused() {
        let text = r#"
[[workflow]]
kind = "twice"
label = "Twice"
category = "platform"
subject_kinds = ["custom"]

[[workflow.step]]
title = "filed"
kind = "task"
ready_when = "true"
title_template = "Open"

[[workflow.step]]
title = "triage"
kind = "task"
ready_when = "steps.filed.done"
title_template = "Triage"
audience = { role = "platform-admin" }
authority_role = "bookkeeper"
terminal = { outcome = "done" }
"#;
        let err = parse_workflows(text, "platform", "<test>")
            .unwrap_err()
            .to_string();
        assert!(err.contains("triage"), "{err}");
        assert!(err.contains("bookkeeper"), "{err}");
    }

    #[test]
    fn carries_field_filled_by_through_and_defaults_it_to_executor() {
        // The filer-field TOML shape: `filled_by = "filer"` on a
        // `[[workflow.step.fields]]` row marks a field admission
        // validates against the FILER. Absent, the field keeps the
        // executor's required-at-done contract — every seed authored
        // before the key existed parses unchanged.
        let text = r#"
[[workflow]]
kind = "with-filer-field"
label = "With Filer Field"
category = "platform"
subject_kinds = ["custom"]

[[workflow.step]]
title = "start"
kind = "task"
ready_when = "true"
title_template = "Open"

[[workflow.step]]
title = "review"
kind = "task"
ready_when = "steps.start.done"
title_template = "Review it"
terminal = { outcome = "done" }

[[workflow.step.fields]]
name = "markdown"
field_type = "string"
required = true
filled_by = "filer"

[[workflow.step.fields]]
name = "decision"
field_type = "string"
required = true
"#;
        let specs = parse_workflows(text, "platform", "<test>").unwrap();
        let fields = &specs[0].steps[1].fields;
        assert_eq!(fields[0].filled_by, boss_core::job::FilledBy::Filer);
        assert_eq!(
            fields[1].filled_by,
            boss_core::job::FilledBy::Executor,
            "an unmarked field stays executor-filled — required-at-done, unchanged"
        );
    }

    /// `executor_class` (backlog 9ca41c08) parses, rides through to the
    /// spec, and passes the publish lint `parse_workflows` runs; a word
    /// outside the three is refused, and an undeclared step stays `None`.
    #[test]
    fn carries_executor_class_through_and_the_lint_accepts_it() {
        let text = |class: &str| {
            format!(
                r#"
[[workflow]]
kind = "with-executor-class"
label = "With Executor Class"
category = "platform"
subject_kinds = ["custom"]

[[workflow.step]]
title = "start"
kind = "task"
ready_when = "true"
title_template = "Open"

[[workflow.step]]
title = "finish"
kind = "task"
ready_when = "steps.start.done"
title_template = "Finish"
terminal = {{ outcome = "done" }}
executor_class = "{class}"
"#
            )
        };
        let specs = parse_workflows(&text("machine"), "platform", "<test>").unwrap();
        assert_eq!(specs[0].steps[0].executor_class, None);
        assert_eq!(
            specs[0].steps[1].executor_class,
            Some(crate::registry::ExecutorClass::Machine)
        );
        assert!(parse_workflows(&text("robot"), "platform", "<test>").is_err());
    }

    #[test]
    fn carries_step_duration_hours_through() {
        // A step may author its own duration (`duration_hours`) —
        // preferred by executors over the StepType kind's
        // `typical_duration_hours`. The key must flow from seed TOML
        // into `StepSpec.duration_hours`; a step without it stays
        // `None` (kind-default pacing).
        let text = r#"
[[workflow]]
kind = "with-duration"
label = "With Duration"
category = "production"
subject_kinds = ["location"]

[[workflow.step]]
title = "trigger"
kind = "task"
ready_when = "true"
title_template = "Open"

[[workflow.step]]
title = "fermentation-start"
kind = "task"
ready_when = "steps.trigger.done"
title_template = "Ferment"
duration_hours = 168.0
terminal = { outcome = "brewed" }
"#;
        let specs = parse_workflows(text, "brewery", "<test>").unwrap();
        let steps = &specs[0].steps;
        assert_eq!(steps[0].duration_hours, None, "unset key stays None");
        assert_eq!(steps[1].duration_hours, Some(168.0));
    }

    #[test]
    fn carries_jobkind_metadata_through() {
        // A Workflow-level `metadata` inline table (the display/routing
        // hint blob — `surfaces` is the first key) must round-trip from
        // the seed TOML into `WorkflowSpec.metadata`, mirroring how
        // `description` flows through. Proves the seed→spec path for
        // the new column.
        let text = r#"
[[workflow]]
kind = "with-surfaces"
label = "With Surfaces"
category = "production"
subject_kinds = ["location"]
metadata = { surfaces = ["qa"] }

[[workflow.step]]
title = "start"
kind = "task"
ready_when = "true"
title_template = "Open"

[[workflow.step]]
title = "done"
kind = "task"
ready_when = "steps.start.done"
title_template = "Done"
terminal = { outcome = "done" }
"#;
        let specs = parse_workflows(text, "brewery", "<test>").unwrap();
        assert_eq!(specs.len(), 1);
        assert_eq!(
            specs[0].metadata,
            serde_json::json!({ "surfaces": ["qa"] }),
            "Workflow-level metadata must round-trip from TOML into the spec"
        );
    }

    #[test]
    fn jobkind_metadata_defaults_to_empty_object_when_absent() {
        // No `metadata` key in the TOML → the spec carries the
        // `platform_seed` default (`{}`), matching the column's
        // DEFAULT '{}'::jsonb.
        let text = r#"
[[workflow]]
kind = "no-surfaces"
label = "No Surfaces"
category = "production"
subject_kinds = ["location"]

[[workflow.step]]
title = "start"
kind = "task"
ready_when = "true"
title_template = "Open"

[[workflow.step]]
title = "done"
kind = "task"
ready_when = "steps.start.done"
title_template = "Done"
terminal = { outcome = "done" }
"#;
        let specs = parse_workflows(text, "platform", "<test>").unwrap();
        assert_eq!(specs[0].metadata, serde_json::json!({}));
    }

    #[test]
    fn parses_optional_description() {
        let text = r#"
[[workflow]]
kind = "described"
label = "Described"
category = "production"
subject_kinds = ["location"]
description = """
Multi-line description
explaining the job.
"""

[[workflow.step]]
title = "start"
kind = "task"
ready_when = "true"
title_template = "Open"

[[workflow.step]]
title = "done"
kind = "task"
ready_when = "steps.start.done"
title_template = "Done"
terminal = { outcome = "done" }
"#;
        let specs = parse_workflows(text, "platform", "<test>").unwrap();
        assert!(
            specs[0]
                .description
                .as_deref()
                .unwrap()
                .contains("Multi-line description")
        );
    }

    // A bad enum literal in metadata_defaults (channel = "in-person"
    // outside the email|phone|meeting|demo|other enum) must be
    // rejected by the load-time gate up front — with the offending
    // value in the message — not surface mid-run.
    #[test]
    fn rejects_metadata_defaults_with_bad_enum_literal() {
        let text = r#"
[[workflow]]
kind = "bad-enum-seed"
label = "Bad Enum Seed"
category = "production"
subject_kinds = ["account"]

[[workflow.step]]
title = "start"
kind = "task"
ready_when = "true"
title_template = "Open"

[[workflow.step]]
title = "outreach"
kind = "outreach"
ready_when = "steps.start.done"
title_template = "Bad outreach"
metadata_defaults = { channel = "in-person", recipient_id = "x" }
terminal = { outcome = "sent" }
"#;
        let err = parse_workflows(text, "platform", "<test>").unwrap_err();
        let SeedLoaderError::LintFailed { file, failures } = err else {
            panic!("expected LintFailed, got {err:?}");
        };
        assert_eq!(file, "<test>");
        assert!(
            failures
                .iter()
                .any(|f| f.contains("channel") && f.contains("in-person")),
            "failure should name the bad field + value, got: {failures:?}"
        );
    }

    #[test]
    fn rejects_unviable_jobkind_missing_terminal() {
        // No terminal step → the viability lint rejects it at load
        // time. Structure is wholly the lint's concern.
        let text = r#"
[[workflow]]
kind = "no-terminal"
label = "No Terminal"
category = "production"
subject_kinds = ["location"]

[[workflow.step]]
title = "start"
kind = "task"
ready_when = "true"
title_template = "Open"
"#;
        let err = parse_workflows(text, "platform", "<test>").unwrap_err();
        let SeedLoaderError::LintFailed { failures, .. } = err else {
            panic!("expected LintFailed, got {err:?}");
        };
        assert!(
            failures.iter().any(|f| f.contains("no terminal")),
            "expected a 'no terminal' lint failure, got: {failures:?}"
        );
    }

    #[test]
    fn empty_file_returns_empty_list() {
        let specs = parse_workflows("", "platform", "<test>").unwrap();
        assert!(specs.is_empty());
    }

    #[test]
    fn round_trips_brewery_seed_bundle() {
        // Smoke test against the actual brewery file. Belt-and-suspenders
        // that the loader's TOML schema matches what the brewery seed
        // bundle ships.
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("..")
            .join("examples/brewery/seeds/workflows.toml");
        let specs = load_workflows_with_owning_team(&path, "brewery").unwrap();
        assert!(!specs.is_empty(), "brewery seed bundle should yield kinds");
        let kinds: Vec<&str> = specs.iter().map(|s| s.kind.as_str()).collect();
        // Sanity-check the ones brewery_e2e exercises.
        for required in &["morning-brew", "wholesale-keg-order", "ingredient-restock"] {
            assert!(
                kinds.contains(required),
                "expected `{required}` in brewery Workflows; got {kinds:?}"
            );
        }
        // Every spec carries the brewery owning_team stamp.
        assert!(specs.iter().all(|s| s.owning_team == "brewery"));
        // Fermentation is the headline fidelity case for spec-authored
        // durations: each morning-brew family ferments for days, not
        // one 8h kind-default workday. Pin the seed values here so the
        // seed bundle and the loader cannot drift apart.
        for (kind, hours) in [
            ("morning-brew", 168.0),
            ("morning-brew-ipa", 168.0),
            ("morning-brew-hazy", 144.0),
            ("morning-brew-stout", 240.0),
            ("morning-brew-lager", 336.0),
        ] {
            let spec = specs.iter().find(|s| s.kind == kind).unwrap_or_else(|| {
                panic!("expected `{kind}` in brewery Workflows");
            });
            let ferment = spec
                .steps
                .iter()
                .find(|s| s.title == "fermentation-start")
                .unwrap_or_else(|| panic!("`{kind}` should have a fermentation-start step"));
            assert_eq!(
                ferment.duration_hours,
                Some(hours),
                "`{kind}` fermentation-start should carry an honest duration"
            );
        }
    }

    /// A directory is a bundle: every `*.toml` in it, in file-name
    /// order regardless of the order they were written, one kind per
    /// file, named for it. Anything that is not a kind file (a README)
    /// is ignored.
    #[test]
    fn a_bundle_directory_loads_its_kind_files_in_name_order() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("zeta.toml"), viable_row("zeta")).unwrap();
        std::fs::write(dir.path().join("alpha.toml"), viable_row("alpha")).unwrap();
        std::fs::write(dir.path().join("README.md"), "# not a kind file\n").unwrap();
        let specs = load_workflows_with_owning_team(dir.path(), "platform").unwrap();
        let kinds: Vec<&str> = specs.iter().map(|s| s.kind.as_str()).collect();
        assert_eq!(kinds, vec!["alpha", "zeta"]);
        assert!(specs.iter().all(|s| s.owning_team == "platform"));
        let files = bundle_files(dir.path()).unwrap();
        let names: Vec<_> = files
            .iter()
            .map(|f| f.file_name().unwrap().to_str().unwrap())
            .collect();
        assert_eq!(names, vec!["alpha.toml", "zeta.toml"]);
    }

    /// The file name IS the kind list. A file named for a kind it does
    /// not hold, or holding two, is refused by name — read wrong, it
    /// would seed a protocol nobody can find by `ls`.
    #[test]
    fn a_kind_file_must_hold_exactly_the_kind_it_is_named_for() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("liar.toml"), viable_row("truth")).unwrap();
        let e = load_workflows(dir.path()).unwrap_err().to_string();
        assert!(e.contains("liar.toml"), "{e}");
        assert!(e.contains("expected kind `liar`"), "{e}");
        assert!(e.contains("[\"truth\"]"), "{e}");

        let dir = tempfile::tempdir().unwrap();
        let two = format!("{}\n{}", viable_row("pair"), viable_row("other"));
        std::fs::write(dir.path().join("pair.toml"), two).unwrap();
        let e = load_workflows(dir.path()).unwrap_err().to_string();
        assert!(
            e.contains("pair.toml") && e.contains("exactly one [[workflow]]"),
            "{e}"
        );
    }

    #[test]
    fn platform_workflow_scope_retains_both_authored_owners_and_content_identities() {
        let before = viable_row("former").replace(
            "subject_kinds = [\"custom\"]",
            "subject_kinds = [\"custom\"]\nmetadata = { owner = \"engineering\" }",
        );
        let after = viable_row("successor").replace(
            "subject_kinds = [\"custom\"]",
            "subject_kinds = [\"custom\"]\nmetadata = { owner = \"operations\" }",
        );
        let scope = platform_workflow_scope(
            Some(("infra/platform/workflows/former.toml", &before)),
            Some(("infra/platform/workflows/successor.toml", &after)),
        )
        .unwrap();
        let former = scope.before.unwrap();
        let successor = scope.after.unwrap();
        assert_eq!(
            (former.kind.as_str(), former.owner.as_str()),
            ("former", "engineering")
        );
        assert_eq!(
            (successor.kind.as_str(), successor.owner.as_str()),
            ("successor", "operations")
        );
        assert_ne!(former.content_sha256, successor.content_sha256);
        assert_eq!(former.path, "infra/platform/workflows/former.toml");

        let old = ("infra/platform/workflows/former.toml", before.as_str());
        let new = ("infra/platform/workflows/successor.toml", after.as_str());
        assert_eq!(
            platform_workflow_scope(Some(old), None).unwrap().before,
            Some(former)
        );
        assert_eq!(
            platform_workflow_scope(None, Some(new)).unwrap().after,
            Some(successor)
        );
        assert!(platform_workflow_scope(Some(old), Some(old)).is_err());
    }

    #[test]
    fn platform_workflow_scope_leaves_legacy_and_conflicting_declarations_unknown() {
        let path = "infra/platform/workflows/former.toml";
        let legacy = viable_row("former");
        let conflict = viable_row("successor");
        let missing = platform_workflow_scope(Some((path, &legacy)), None).unwrap_err();
        assert!(missing.to_string().contains("no explicit owner station"));
        let mismatch = platform_workflow_scope(Some((path, &conflict)), None).unwrap_err();
        assert!(mismatch.to_string().contains("matching the file's kind"));
        assert!(platform_workflow_scope(None, None).is_err());
    }

    /// A bundle directory with no kind files is a wrong path, not an
    /// empty bundle — the seed must not report "nothing to do" over a
    /// typo.
    #[test]
    fn an_empty_bundle_directory_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("README.md"), "# nothing here\n").unwrap();
        let e = load_workflows(dir.path()).unwrap_err().to_string();
        assert!(e.contains("no *.toml kind files"), "{e}");
    }

    /// A lint failure inside a directory names the FILE, so the author
    /// of a thirty-file bundle is not sent to grep for the row.
    #[test]
    fn a_directory_lint_failure_names_the_kind_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ok.toml"), viable_row("ok")).unwrap();
        std::fs::write(
            dir.path().join("broken.toml"),
            r#"
[[workflow]]
kind = "broken"
label = "Broken"
category = "platform"
subject_kinds = ["custom"]
[[workflow.step]]
title = "opened"
kind = "trigger"
ready_when = "true"
"#,
        )
        .unwrap();
        match load_workflows(dir.path()) {
            Err(SeedLoaderError::LintFailed { file, .. }) => {
                assert!(file.ends_with("broken.toml"), "{file}")
            }
            other => panic!("expected a lint failure naming broken.toml, got {other:?}"),
        }
    }

    /// `metadata_schema` and `entitlements` are authorable.
    ///
    /// They were not until 2026-09-10, and the gap was found backfilling
    /// `publish-request`: its live row carries a JSON Schema over the
    /// Job metadata (`branch`, `head_sha`, `base_sha`, `bundle_b64`),
    /// and with no TOML key for it the bundle file would have described
    /// the protocol while silently dropping the half that says what a
    /// packet must carry. A fresh database would have got a
    /// `publish-request` with `metadata_schema = {}`. That is the "a
    /// file that disagrees with the live row replaces one problem with
    /// a worse one" failure, and an exemption would have hidden it.
    ///
    /// Absent keys still deserialize to `Value::Null` and so keep
    /// `platform_seed`'s `{}` — every file authored before this reads
    /// exactly as it did.
    #[test]
    fn internal_wait_bounds_are_owned_by_the_authored_protocols() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../infra/platform/workflows");
        for (file, slug) in [
            ("gate-run.toml", "record-verdict"),
            ("ship-a-change.toml", "review"),
            ("ship-a-change.toml", "landed-review"),
        ] {
            let rows = load_workflows(root.join(file)).unwrap();
            let step = rows[0]
                .steps
                .iter()
                .find(|step| step.title == slug)
                .unwrap();
            assert!(
                step.duration_hours
                    .is_some_and(|hours| hours.is_finite() && hours > 0.0),
                "{file}/{slug} requires its own positive recorded bound"
            );
        }
    }

    #[test]
    fn the_agent_protocol_declares_the_copied_claim_receipt() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../infra/platform/workflows");
        let rows = load_workflows(root.join("agent-run.toml")).unwrap();
        assert_eq!(
            rows[0]
                .metadata_schema
                .pointer("/properties/claim_receipt/type"),
            Some(&serde_json::json!("object")),
            "the run protocol must describe the native claim receipt"
        );
    }

    #[test]
    fn the_car_registry_declares_the_clean_window_record() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../infra/platform/workflows");
        let rows = load_workflows(root.join("ship-a-change.toml")).unwrap();
        let window = rows[0]
            .metadata_schema
            .pointer("/properties/waits_on/properties/clean_window")
            .expect("the supported wait declaration must describe its clean window");
        assert_eq!(
            window["required"],
            serde_json::json!(["begin_at", "duration_seconds"])
        );
        assert_eq!(window["properties"]["begin_at"]["format"], "date-time");
        assert_eq!(window["properties"]["duration_seconds"]["minimum"], 1);
    }

    #[test]
    fn a_released_car_review_accepts_the_existing_unmarked_hold_shapes() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../infra/platform/workflows");
        let rows = load_workflows(root.join("ship-a-change.toml")).unwrap();
        let review = rows[0]
            .steps
            .iter()
            .find(|step| step.title == crate::car::REVIEW_SLUG)
            .unwrap();
        for hold in [
            serde_json::json!(false),
            serde_json::Value::Null,
            serde_json::json!(""),
        ] {
            let metadata =
                serde_json::json!({"pr_url": "https://forge.invalid/pulls/1", "hold": hold});
            assert!(crate::stranded::marked(&metadata, "hold").is_none());
            assert!(
                crate::step_registry::StepRegistry::validate_authored_fields(
                    &review.fields,
                    &metadata
                )
                .is_ok(),
                "a boardable released car must complete review with its existing hold marker: {metadata}"
            );
        }
    }

    #[test]
    fn a_review_completion_keeps_person_releaser_marks_as_context() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../infra/platform/workflows");
        let rows = load_workflows(root.join("ship-a-change.toml")).unwrap();
        let review = rows[0]
            .steps
            .iter()
            .find(|step| step.title == crate::car::REVIEW_SLUG)
            .unwrap();
        for releaser in [
            serde_json::json!(true),
            serde_json::json!(false),
            serde_json::json!(7),
            serde_json::json!(["operator"]),
            serde_json::json!({"operator": "person"}),
        ] {
            let metadata = serde_json::json!({"pr_url": "https://forge.invalid/pulls/1", "releaser": releaser});
            assert!(
                crate::step_registry::StepRegistry::validate_authored_fields(
                    &review.fields,
                    &metadata
                )
                .is_ok(),
                "door-owned reservation context must not wedge a person's completed release: {metadata}"
            );
        }
    }

    /// The wait is door-owned context, not an executor answer (5101e080).
    /// Declaring these heterogeneous markers as strings rejects a released
    /// hold:false when the conductor closes the car and invites a generic
    /// field editor to bypass the hold door's head-binding cleanup.
    #[test]
    fn the_car_review_step_keeps_door_written_waits_out_of_executor_fields() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../infra/platform/workflows");
        let rows = load_workflows(root.join("ship-a-change.toml")).unwrap();
        let review = rows[0]
            .steps
            .iter()
            .find(|step| step.title == crate::car::REVIEW_SLUG)
            .expect("ship-a-change has a review step");
        let hold_body = crate::car::hold_body(&serde_json::json!({}), "why");
        assert_eq!(hold_body, serde_json::json!({"hold": "why"}));
        for name in hold_body
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .chain([
                crate::car::RELEASER,
                crate::car::HOLD_SHA,
                crate::car::RELEASE,
            ])
        {
            assert!(
                !review.fields.iter().any(|field| field.name == name),
                "door-written `{name}` must remain context rather than an editable executor field"
            );
        }
    }

    #[test]
    fn a_row_can_author_its_metadata_schema_and_entitlements() {
        let text = r#"
[[workflow]]
kind = "schema-bearing"
label = "Schema bearing"
category = "platform"
subject_kinds = ["custom"]
metadata_schema = { type = "object", required = ["branch"], properties = { branch = { type = "string" } } }
entitlements = { approve = ["platform-admin"] }

[[workflow.step]]
title = "opened"
kind = "trigger"
ready_when = "true"

[[workflow.step]]
title = "done"
kind = "outcome"
ready_when = "steps.opened.done"
terminal = { outcome = "completed" }
"#;
        let specs = parse_workflows(text, "platform", "<test>").unwrap();
        assert_eq!(
            specs[0].metadata_schema,
            serde_json::json!({
                "type": "object",
                "required": ["branch"],
                "properties": { "branch": { "type": "string" } },
            })
        );
        assert_eq!(
            specs[0].entitlements,
            serde_json::json!({ "approve": ["platform-admin"] })
        );

        // Omitted means the seed default, not null.
        let plain = parse_workflows(&viable_row("plain"), "platform", "<test>").unwrap();
        assert_eq!(plain[0].metadata_schema, serde_json::json!({}));
        assert_eq!(plain[0].entitlements, serde_json::json!({}));
    }

    /// A bundle key the loader does not read is a declaration that
    /// reaches no mechanism — CLAUDE.md's mostly-sure/absolutely-sure
    /// distinction as a code smell (backlog a2358e7c). `owning_team`
    /// was the measured instance: 64 files declared it, the loader
    /// dropped it on the floor and stamped `default_owner`, and three
    /// platform files said `it` while every live row said `platform`.
    /// Every sibling bundle struct in this file already carries
    /// `deny_unknown_fields`; the workflow one did not, so a typo'd
    /// `ready_when` would have been dropped just as quietly.
    #[test]
    fn a_bundle_key_the_loader_does_not_read_is_refused() {
        let unknown_on_workflow = r#"
[[workflow]]
kind = "typo"
label = "Typo"
category = "platform"
subject_kinds = ["custom"]
owning_teams = "platform"

[[workflow.step]]
title = "opened"
kind = "trigger"
ready_when = "true"

[[workflow.step]]
title = "done"
kind = "outcome"
ready_when = "steps.opened.done"
terminal = { outcome = "completed" }
"#;
        let e = parse_workflows(unknown_on_workflow, "platform", "<test>")
            .unwrap_err()
            .to_string();
        assert!(e.contains("owning_teams"), "{e}");

        let unknown_on_step = r#"
[[workflow]]
kind = "typo"
label = "Typo"
category = "platform"
subject_kinds = ["custom"]

[[workflow.step]]
title = "opened"
kind = "trigger"
readywhen = "true"
"#;
        let e = parse_workflows(unknown_on_step, "platform", "<test>")
            .unwrap_err()
            .to_string();
        assert!(e.contains("readywhen"), "{e}");
    }

    /// `owning_team` is now READ, and the only thing it may say is the
    /// owner this loader stamps: the tenant loader stamps the tenant
    /// id and the platform loader stamps `platform`, so a file naming
    /// a third value is claiming something no publish could ever make
    /// true (the drift lint took the field off its comparison list for
    /// exactly this reason). Refused by kind, naming both values.
    #[test]
    fn an_owning_team_the_loader_will_not_honour_is_refused() {
        let mut row = viable_row("owned");
        row.insert_str(
            row.find("[[workflow.step]]").expect("the row has steps"),
            "owning_team = \"it\"\n",
        );
        let e = parse_workflows(&row, "platform", "<test>")
            .unwrap_err()
            .to_string();
        assert!(e.contains("owned"), "names the kind: {e}");
        assert!(e.contains("owning_team"), "{e}");
        assert!(e.contains("\"it\""), "names what the file claims: {e}");
        assert!(e.contains("platform"), "names what is stamped: {e}");

        // Agreeing is fine, and still stamps the same value.
        let agrees = parse_workflows(&row, "it", "<test>").unwrap();
        assert_eq!(agrees[0].owning_team, "it");

        // Omitted is fine, and stamps the owner the caller gave.
        let silent = parse_workflows(&viable_row("silent"), "a-tenant", "<test>").unwrap();
        assert_eq!(silent[0].owning_team, "a-tenant");
    }

    fn viable_row(kind: &str) -> String {
        format!(
            r#"[[workflow]]
kind = "{kind}"
label = "{kind}"
category = "platform"
subject_kinds = ["custom"]
[[workflow.step]]
title = "opened"
kind = "trigger"
ready_when = "true"
[[workflow.step]]
title = "done"
kind = "outcome"
ready_when = "steps.opened.done"
terminal = {{ outcome = "completed" }}
"#
        )
    }
}
