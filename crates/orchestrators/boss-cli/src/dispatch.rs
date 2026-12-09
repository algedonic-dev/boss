//! `boss dispatch <packet> [--step <slug>] [--model M --budget B
//! --effort E]` — hand a protocol step to an agent, as a packet.
//!
//! `boss dispatch --next [--station <tree station>]` is the same verb
//! taking its packet from a QUEUE instead of from the caller (design
//! 8382bbb2, backlog 923b6571) — the durable inbox: the executor's own
//! tree station and its subtree, filtered by what it may claim (design
//! 6e42c6de). See the section above [`next_at`] for why that is the
//! whole difference that matters.
//!
//! WHY THIS IS A VERB (design c87fb59b, decided 2026-09-18; car 2,
//! backlog 39d0b528). Until this landed, dispatching a builder was
//! five hand acts in the operator's terminal: read the packet, write a
//! brief, paste a rules file from /tmp, pick a model and a budget from
//! memory, and paste the lot into the Agent tool — and the run itself
//! existed nowhere in the record. Car 1 put the model, the budget and
//! the effort on the step's own Workflow row as its `agent` block; this
//! verb is the door that READS it, so a run takes the protocol's
//! settings and the record says so.
//!
//! WHAT IT DOES, in order — and each write is confirmed by reading it
//! back, the rule every filing verb here follows:
//!
//! 1. Reads the packet and picks the step: `--step <slug>`, or the one
//!    step the packet is AT when there is exactly one (two open steps
//!    is a refusal that lists them).
//! 2. Resolves the step's agent block. The packet first — car 1
//!    projects the block onto the materialised step as `agent_profile`
//!    / `agent_model` / `agent_budget_usd` / `agent_effort`, and "the
//!    claim door reads the packet, never the spec" is that car's own
//!    rule — then the ACTIVE Workflow row's step, for a packet
//!    materialised before the row declared one (this packet's own
//!    `build` was: opened 17:33, the block landed 18:11). Neither is a
//!    REFUSAL that names the fix: add `agent = { profile = …, model =
//!    …, budget_usd = …, effort = … }` to the step in its Workflow row.
//!    `--model`, `--budget`, `--effort` OVERRIDE only what they name;
//!    a model the rate card cannot price and an effort outside
//!    low|medium|high are refused the way the publish lint refuses
//!    them, so a run is never priced against nothing.
//!    THE HOSTING DOOR sits between 1 and 2 (a479faf7; design 01c3cc3f
//!    reader 3): a packet that declares the paths its change will
//!    touch (`metadata.paths`) is judged against the instance's edit
//!    level (`GET /api/tenant/edit-level`, the tenant manifest's
//!    `[meta] edit_level`) with the one predicate the gate's lint also
//!    reads, `boss_core::tiers::TierMap::first_above` — refused before
//!    an agent spends, naming the first path, its tier and the level.
//!    A packet declaring no paths is admitted here; the gate decides
//!    on the diff. An instance declaring no level enforces nothing.
//!    THE VENUE DOOR follows the block (backlog 10b07b73; the tenant
//!    lane, 6a34e9bc): a packet whose `metadata.tenant_repo` names a
//!    repo an instance serves is briefed as the tenant builder when its
//!    block names a `car`-lane profile — whose worktree, gate and probe
//!    are all this tree's — and a repo no instance serves is refused
//!    ([`venue`]). That run ends `delivered`, and `--report` lands it
//!    only on the copied `boss tenant check` PASS
//!    ([`tenant_receipt_verdict`]).
//! 3. Claims the step as the actor running the verb (`BOSS_ACTOR`;
//!    unnamed, the claim is refused before anything is filed) through
//!    the claim door — a Ready→Active compare-and-set that answers 409
//!    with the holder, so two operators dispatching one step is a
//!    refusal naming the other, not two runs.
//! 4. Files the `agent-run` packet with the settings, the actor and
//!    the host on it, and the rendered brief as `brief` — the record
//!    of what the agent was told. Not the worktree: this verb's cwd is
//!    the dispatcher's, and the builder's own gate stamps the real one
//!    (backlog a3355e14).
//! 5. Prints the EXACT prompt: `boss brief`'s rendering (the packet,
//!    the invariants, the rules document for the profile) and the run
//!    id — what the operator pastes into the Agent tool today and what
//!    a runner reads later — and completes the run's `briefed` step
//!    with the prompt's size, so the run is at `building` the moment
//!    the prompt exists.
//!
//! THE EFFORT SELECTS THE CPU (backlog e720dd00, 2026-09-19). The
//! block's `effort` was resolved, validated, written onto the run
//! packet and printed in the prompt — and applied by nothing: the
//! harness takes reasoning effort from an agent DEFINITION, and there
//! were none, so every builder recorded `effort = high` and ran at the
//! session default. A packet asserting a property of a run that is not
//! true of that run is the mostly-sure shape the correctness protocol
//! refuses, and the honest repair is to make the declaration select
//! something. It now names a definition — `.claude/agents/effort-<v>.md`,
//! one per value [`boss_jobs::agent_spec::Effort`] admits, identical
//! but for the `effort:` line so a series across them varies reasoning
//! budget and nothing else — in the prompt ([`effort_line`]) and on the
//! Agent call itself, where the hook sets `subagent_type`
//! ([`crate::dispatch_hook::updated_input`]). What that buys is
//! "declared and NAMED", not "provably applied": that the harness
//! honours the key is attested by its documentation (sub-agents,
//! Advanced Fields, v2.1.278), and a model cannot introspect its own
//! thinking budget, so no probe available to us measures the effort
//! took. The tests pin what is checkable — a definition for every
//! declarable effort, its effort matching its name, its model fixed,
//! and the prompt naming the right one.
//!
//! The prompt goes to stdout and every status line to stderr, so
//! `boss dispatch <packet> > prompt.txt` is the prompt and nothing else.
//!
//! `boss dispatch --report <run> --summary S [--spend-usd D] [--tokens
//! N | IN,OUT]` is the OTHER end of the run (car 3, backlog cb78818d —
//! car 2's second loose end): the builder's handback, recorded by the
//! operator who read it today and by the runner later. It writes the
//! report onto the run packet (`report`, `spend_usd`, `tokens` — the
//! keys the agent-run schema names for a later hand), completes the
//! run's `reported` step when the green has opened it (the run lands
//! on that), and records the finish in `agent_runs` — the row the claim
//! door reads an actor's hour-window spend from, priced by the rate
//! card at its two rates when the tokens are a split and at the model's
//! declared blend when they are a total, with the basis named either
//! way (`PricingBasis`; design 91a9bfe7). Idempotent end to end: the packet PATCH
//! merges, a completed `reported` is left as it is, and the run row is
//! keyed on the run's id. That last key is INSERT-ONCE, so a second
//! report changes no row: an identical retry says the record already
//! there stands, and one carrying a different count is refused naming
//! both figures, rather than printing the held row's price as though
//! it were this command's answer ([`record_line`], backlog b4fd594e).
//! And once the run is GREEN, the report frees its worktree's cargo
//! target on the dev pod scratch, recording the bytes on the run as
//! `scratch_target` ([`crate::scratch_target`], backlog 4e17c49d); a run
//! that is not green keeps it for the rescue, and a target the gate's
//! waiter already freed at the green keeps that record (a3355e14). A
//! reviewer run never gates, so its tree's target is freed once its
//! `building` closes instead (backlog ff1d274f).

use anyhow::{Context, Result, bail};
use boss_jobs::agent_runs::{PricingBasis, TokenUsage};
use serde_json::{Value, json};
use std::path::Path;

/// The kind this verb files.
pub(crate) const RUN_KIND: &str = "agent-run";

/// The step `boss dispatch` completes once the prompt is printed.
pub(crate) const BRIEFED_SLUG: &str = "briefed";

/// What a run is launched with, resolved from the block and the
/// overrides.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Settings {
    pub profile: String,
    pub model: String,
    pub budget_usd: f64,
    pub effort: String,
    pub executor_provenance: boss_jobs::executor_attestation::ExecutorProvenanceRequirement,
}

/// Explicit choices for a dispatch. Absent flags leave the block and
/// ordinary named claim route as they are.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Overrides {
    pub model: Option<String>,
    pub budget_usd: Option<f64>,
    pub effort: Option<String>,
    pub resume_recovery: bool,
}

/// The block as car 1 projects it onto a materialised step: four
/// plain keys, all present or the step declares none — read by
/// `boss_jobs::agent_spec::projected`, the reader the station queue
/// and the claim door also use (backlog 51aef4dd), so what counts as
/// "carries a projection" is decided once.
pub(crate) fn block_on_step(step: &Value) -> Option<Settings> {
    let a = boss_jobs::agent_spec::projected(step.get("metadata")?)?;
    Some(Settings {
        profile: a.profile,
        model: a.model,
        budget_usd: a.budget_usd,
        effort: a.effort.as_str().to_string(),
        executor_provenance: a.executor_provenance,
    })
}

/// The block on a Workflow row's step, as `GET /api/workflows/{kind}`
/// serves the spec (`steps[].agent`).
pub(crate) fn block_in_row(row: &Value, slug: &str) -> Option<Settings> {
    let step = row
        .get("steps")
        .and_then(Value::as_array)?
        .iter()
        .find(|s| s.get("title").and_then(Value::as_str) == Some(slug))?;
    let a: boss_jobs::agent_spec::AgentSpec =
        serde_json::from_value(step.get("agent")?.clone()).ok()?;
    Some(Settings {
        profile: a.profile,
        model: a.model,
        budget_usd: a.budget_usd,
        effort: a.effort.as_str().to_string(),
        executor_provenance: a.executor_provenance,
    })
}

/// THE reader of a step's agent settings, and the only one (backlog
/// dacee8cc): the projection the packet carries, else the block the
/// active Workflow row declares for that step. `row` is what the
/// caller has in hand — `None` asks whether the step can answer alone,
/// which is how a caller that reads the row lazily stays lazy.
///
/// It exists because the fallback arrived twice by repair rather than
/// once by design, and the two copies did not agree. `boss dispatch`
/// required all four projected keys (half a projection is none, since
/// they are written together); `boss brief` read `agent_profile` alone,
/// so a half-projected step briefed a human in one lane and dispatched
/// an agent in the other. CLAUDE.md 9a: a fact that lives twice gets
/// collapsed if it can be, and this one could.
///
/// The fallback is needed because the projection is copied at OPEN
/// time, like the procedure, so every packet admitted before its kind
/// declared an agent block has none. Measured 2026-09-22 against the
/// live system of record: 195 open steps whose active row declares a
/// block carry no `agent_` key — 186 page-audit, 8 backlog-item, 1
/// user-feedback. Back-filling them is NOT the answer: an in-flight
/// packet is pinned to the version it was admitted under, and writing
/// v3's block onto a v1 packet would make the record state a
/// declaration that version never made.
///
/// Its typed twin is `boss_jobs::agent_spec::resolved`, which the
/// station queue and the claim door use (backlog 51aef4dd): the same
/// rule over a `Step` and a `WorkflowSpec` rather than the JSON this
/// verb reads, sharing `projected` so "carries a projection" is decided
/// once. The row half stays here because this verb holds the row as
/// served JSON, not as a parsed spec.
///
/// The row half answers only when the pinned step declares the same
/// fields as the row's step (`boss_jobs::agent_spec::same_contract`,
/// backlog 09b354e7): otherwise the block was written for a contract
/// the packet does not run, and [`pinned_skew_refusal`] says so.
pub(crate) fn settings_for(step: &Value, row: Option<&Value>) -> Option<Settings> {
    block_on_step(step).or_else(|| {
        let slug = step.get("spec_slug").and_then(Value::as_str)?;
        let row = row?;
        if !contract_agrees(step, row, slug) {
            return None;
        }
        block_in_row(row, slug)
    })
}

/// The `fields` a step (packet or row, same serde shape) declares. An
/// absent key is none, as the serde default reads it; an unreadable one
/// is `None`, which [`contract_agrees`] counts as disagreement — a
/// contract it cannot read is not one it can vouch for.
fn declared_fields(step: &Value) -> Option<Vec<boss_core::job::StepField>> {
    match step.get("fields") {
        None | Some(Value::Null) => Some(Vec::new()),
        Some(v) => serde_json::from_value(v.clone()).ok(),
    }
}

/// Whether the packet's pinned `step` and `row`'s step `slug` declare
/// the same fields — the one rule, `boss_jobs::agent_spec::same_contract`,
/// that the station queue and the claim door also apply.
fn contract_agrees(step: &Value, row: &Value, slug: &str) -> bool {
    let Some(row_step) = row.get("steps").and_then(Value::as_array).and_then(|s| {
        s.iter()
            .find(|s| s.get("title").and_then(Value::as_str) == Some(slug))
    }) else {
        return false;
    };
    match (declared_fields(step), declared_fields(row_step)) {
        (Some(pinned), Some(active)) => boss_jobs::agent_spec::same_contract(&pinned, &active),
        _ => false,
    }
}

/// The refusal a pinned step gets when the active row declares a block
/// for a DIFFERENT contract (backlog 09b354e7): it names the step, both
/// versions and the convert that moves the packet — or a human, since
/// the step is still workable by one under the version it runs. `None`
/// when the row's block would not have applied anyway.
pub(crate) fn pinned_skew_refusal(job: &Value, step: &Value, row: &Value) -> Option<String> {
    let slug = step.get("spec_slug").and_then(Value::as_str)?;
    block_in_row(row, slug)?;
    if contract_agrees(step, row, slug) {
        return None;
    }
    let kind = job.get("kind").and_then(Value::as_str).unwrap_or("?");
    let packet = crate::envelope::job_id(job).unwrap_or("?");
    let packet = &packet[..8.min(packet.len())];
    let version = |v: &Value, key: &str| {
        v.get(key)
            .and_then(Value::as_i64)
            .map_or_else(|| "v?".to_string(), |n| format!("v{n}"))
    };
    let (pinned, active) = (version(job, "workflow_version"), version(row, "version"));
    Some(format!(
        "step `{slug}` of {kind} {pinned} (the version packet {packet} is pinned to) declares no \
         agent block, and {active}'s `{slug}` declares one for different fields — a run briefed \
         from {active} would be asked for a contract this step does not have. Move the packet \
         with `boss job convert {packet} --to {active}`, or give the step to a human"
    ))
}

/// The refusal a step with no block gets: it names the fix, in the
/// row's own syntax.
///
/// The fix used to end in `boss workflow publish {kind}` for every kind —
/// the one door a hold does not bind, named by a machine for a kind that
/// may be held out of the publish (review 8d088b41 of car 052016d7,
/// finding F4). So the publish is named ONLY when the tree's holds were
/// read and say the kind is open; held, unreadable and not read each
/// name the row and say why no publish follows.
///
/// And the row it names must be one THIS TREE carries (backlog
/// f4696e6c). A delivered tenant's kind — `receive-a-sponsorship`,
/// owning_team `algedonic`, authored in the repo instances.toml names as
/// `tenant_repo` — has no file under infra/platform/workflows, and the
/// lint the-live-protocols-are-the-authored-protocols refuses this tree
/// one. The refusal named that absent file and the platform publish
/// anyway, and on 2026-10-19 a nomination and a builder run (ea48b00a)
/// went to finding nothing here to change.
///
/// The wording is chosen from the RECORD, the row's `owning_team`
/// (`owner`, when the row was read), and not from the file's absence
/// alone (review 7a7fa1c8 of car 8a15613c, F1): a kind can be authored in
/// this tree outside infra/platform/workflows — `repair-a-train` is
/// written by the migration 132-repair-a-train.sql, owning_team
/// `platform`, with no file there and no agent block on any step — and
/// absence alone sent it toward the tenant repo, the same misdirection
/// pointed the other way. So: a platform-owned row keeps the platform
/// wording, whose file is the lint's named home for it (said to be
/// absent, and named as the file to create, when it is); only a row owned
/// by someone else, with no file here, gets [`tenant_kind_refusal`]; and
/// a row that was not read, or a file whose presence could not be
/// checked, is said rather than guessed ([`unknown_author_refusal`]).
pub(crate) fn no_block_refusal_in(
    repo: &Path,
    kind: &str,
    slug: &str,
    owner: Option<&str>,
) -> String {
    let platform = || {
        no_block_refusal(
            kind,
            slug,
            crate::workflow::drift_hold_in(repo, kind).as_ref(),
        )
    };
    let path = platform_row_path(kind);
    // try_exists, not is_file: an I/O error is not an absence (F3).
    let present = repo.join(&path).try_exists();
    if owner == Some(PLATFORM_TEAM) {
        return match present {
            Ok(false) => format!(
                "{}. This checkout carries no {path} yet: {kind} is the platform's (written \
                 elsewhere in this tree, e.g. by a migration), and that file is where a platform \
                 row is authored — create it from the live row (`boss-api GET \
                 /api/workflows/{kind}`) with the block added",
                platform()
            ),
            _ => platform(),
        };
    }
    let sources = || {
        std::fs::read_to_string(repo.join(crate::brief::INSTANCES))
            .map(|body| crate::brief::tenant_sources(&body))
            .map_err(|e| format!("{} could not be read: {e}", crate::brief::INSTANCES))
    };
    match (present, owner) {
        (Ok(true), _) => platform(),
        (Ok(false), Some(owner)) => tenant_kind_refusal(kind, slug, Some(owner), sources()),
        (Ok(false), None) => unknown_author_refusal(
            kind,
            slug,
            format!(
                "its Workflow row was not read, so its owning_team is not known, and this \
                 checkout carries no {path}"
            ),
            sources(),
        ),
        (Err(e), _) => unknown_author_refusal(
            kind,
            slug,
            format!("whether this checkout carries {path} could not be read ({e})"),
            sources(),
        ),
    }
}

/// The `owning_team` of every row this tree authors (all 75 files under
/// infra/platform/workflows on 2026-10-22, and the migration-written
/// repair-a-train).
const PLATFORM_TEAM: &str = "platform";

/// What instances.toml says about where tenants are authored, as one
/// clause: the repos, or why none can be named. With more than one repo
/// it says that which one authors `kind` is not recorded here (F3).
fn tenant_repos_said(
    kind: &str,
    sources: std::result::Result<Vec<crate::brief::TenantSource>, String>,
) -> String {
    use crate::brief::INSTANCES;
    match sources {
        Ok(s) if !s.is_empty() => {
            let named: Vec<String> = s
                .iter()
                .map(|t| format!("{} ([{}] tenant_repo)", t.repo, t.instance))
                .collect();
            let which = if named.len() > 1 {
                format!(" (which of them authors {kind} is not recorded in this tree)")
            } else {
                String::new()
            };
            format!(
                "{INSTANCES} delivers tenants from {}{which}",
                named.join(", ")
            )
        }
        Ok(_) => format!(
            "{INSTANCES} names no tenant_repo, so where {kind} is authored cannot be read from \
             this tree"
        ),
        Err(said) => said,
    }
}

/// [`no_block_refusal_in`]'s wording when who authors the row cannot be
/// told from here: both homes are named, each with its condition, and
/// neither is chosen for the reader.
fn unknown_author_refusal(
    kind: &str,
    slug: &str,
    why: String,
    sources: std::result::Result<Vec<crate::brief::TenantSource>, String>,
) -> String {
    let repos = tenant_repos_said(kind, sources);
    format!(
        "step `{slug}` of {kind} declares no agent block, so nothing says which model, at what \
         effort, under what spend — and who authors {kind} cannot be told here: {why}. Read its \
         owning_team (`boss-api GET /api/workflows/{kind}`): if it is `{PLATFORM_TEAM}`, add \
         `{BLOCK_EXAMPLE}` to that step in {path}; if it is a tenant's, add it in the tenant \
         repo's own Workflow row ({repos}), through a packet carrying metadata.{TENANT_REPO_KEY}",
        path = platform_row_path(kind),
    )
}

/// Where this tree authors a platform kind's Workflow row.
fn platform_row_path(kind: &str) -> String {
    format!("infra/platform/workflows/{kind}.toml")
}

/// The block a refusal asks for, in the row's own syntax.
const BLOCK_EXAMPLE: &str =
    "agent = { profile = \"builder\", model = \"opus-5-5\", budget_usd = 5, effort = \"high\" }";

/// [`no_block_refusal_in`]'s wording for a row owned by someone other
/// than the platform that this tree carries no file for: the repos
/// instances.toml delivers tenants from, and the tenant lane — a packet
/// carrying `metadata.tenant_repo` is briefed as
/// [`TENANT_BUILDER_PROFILE`] by the venue door. The platform file is
/// named only as ABSENT, never as the place to add the block, and the
/// platform publish is not named at all. An instances file that cannot
/// be read is said, not read as naming no repo.
pub(crate) fn tenant_kind_refusal(
    kind: &str,
    slug: &str,
    owner: Option<&str>,
    sources: std::result::Result<Vec<crate::brief::TenantSource>, String>,
) -> String {
    let owner = owner.map_or_else(String::new, |o| format!(" (owning_team {o})"));
    let repos = tenant_repos_said(kind, sources);
    format!(
        "step `{slug}` of {kind} declares no agent block, so nothing says which model, at what \
         effort, under what spend — and this tree carries no {path} to add one to: {kind}{owner} \
         is authored outside it, and no publish from here is its door. {repos}. Add `{BLOCK_EXAMPLE}` \
         to that step in the tenant repo's own Workflow row, through a packet carrying \
         metadata.{TENANT_REPO_KEY}, which `boss dispatch` briefs as `{TENANT_BUILDER_PROFILE}` \
         in the tenant lane",
        path = platform_row_path(kind),
    )
}

/// [`no_block_refusal_in`]'s wording, over an answer already in hand.
pub(crate) fn no_block_refusal(
    kind: &str,
    slug: &str,
    hold: Option<&crate::workflow::DriftHold>,
) -> String {
    use crate::workflow::DriftHold;
    let then = match hold {
        Some(DriftHold::Open) => format!(
            ", then `boss workflow publish {kind} {}`)",
            platform_row_path(kind)
        ),
        Some(DriftHold::Held(source, why, lifts)) => format!(
            ") — and no publish from here: {kind} is HELD out of the publish ({source}): {why} \
             A held row goes live at a person's deliberate publish; what lifts the hold: {lifts}"
        ),
        Some(DriftHold::Unreadable(said)) => format!(
            ") — and no publish is named here: whether {kind} is held out of the publish could \
             not be read ({said})"
        ),
        None => format!(
            ") — and no publish is named here: whether {kind} is held out of the publish was not \
             read (this checkout carries no infra/gcp/workflow-holds.py)"
        ),
    };
    format!(
        "step `{slug}` of {kind} declares no agent block, so nothing says which model, at \
         what effort, under what spend — add `{BLOCK_EXAMPLE}` to that step in its Workflow \
         row ({path}{then}",
        path = platform_row_path(kind),
    )
}

/// The settings a run launches with: the block, with each override
/// laid over the one value it names, and the result checked the way
/// the publish lint checks a block — a model the rate card cannot
/// price, a budget that is not positive, an effort outside the set.
pub(crate) fn resolve(block: Settings, over: &Overrides) -> std::result::Result<Settings, String> {
    let settings = Settings {
        profile: block.profile,
        model: over.model.clone().unwrap_or(block.model),
        budget_usd: over.budget_usd.unwrap_or(block.budget_usd),
        effort: over.effort.clone().unwrap_or(block.effort),
        executor_provenance: block.executor_provenance,
    };
    let effort: boss_jobs::agent_spec::Effort = serde_json::from_value(json!(settings.effort))
        .map_err(|_| {
            format!(
                "effort `{}` is not one of low, medium, high",
                settings.effort
            )
        })?;
    let spec = boss_jobs::agent_spec::AgentSpec {
        profile: settings.profile.clone(),
        model: settings.model.clone(),
        budget_usd: settings.budget_usd,
        effort,
        executor_provenance: settings.executor_provenance,
    };
    match boss_jobs::agent_spec::refusal(&spec) {
        Some(why) => Err(why),
        None => Ok(settings),
    }
}

/// The step to dispatch: the named one, which must be open; or the
/// one open step when nothing is named. Two open steps is a refusal
/// that lists them, never a guess.
pub(crate) fn choose_step<'a>(
    job: &'a Value,
    slug: Option<&str>,
) -> std::result::Result<&'a Value, String> {
    let steps = crate::envelope::steps(job);
    let short = crate::envelope::job_id(job)
        .map(|id| &id[..8.min(id.len())])
        .unwrap_or("?");
    let open: Vec<&Value> = steps
        .iter()
        .copied()
        .filter(|s| crate::envelope::step_line(s).now)
        .collect();
    match slug {
        Some(slug) => {
            let step = steps
                .iter()
                .copied()
                .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some(slug))
                .ok_or_else(|| format!("packet {short} has no step `{slug}`"))?;
            let line = crate::envelope::step_line(step);
            if !line.now {
                return Err(format!(
                    "packet {short}'s `{slug}` is {} — only a ready or active step can be \
                     dispatched",
                    line.status
                ));
            }
            Ok(step)
        }
        None => match open.as_slice() {
            [one] => Ok(one),
            [] => Err(format!(
                "packet {short} has no ready or active step — nothing to dispatch"
            )),
            many => Err(format!(
                "packet {short} is at {} steps — say which with --step: {}",
                many.len(),
                many.iter()
                    .map(|s| crate::envelope::step_line(s).slug)
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        },
    }
}

/// The paths a packet declares its change will touch — `metadata.paths`,
/// an array of tree-relative path strings. The hosting door's input
/// (a479faf7): a packet that declares none is admitted here and the
/// gate decides on the diff.
pub(crate) fn declared_paths(job: &Value) -> Vec<String> {
    job.get("metadata")
        .and_then(|m| m.get(PATHS_KEY))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// The packet metadata key the door reads.
pub(crate) const PATHS_KEY: &str = "paths";

/// The packet metadata key that says the deliverable lives in ANOTHER
/// repository — a tenant repo, named the way `infra/cluster/instances.toml`
/// names one (`tenant_repo = "david/algedonic-llc"`). Absent, the
/// deliverable is this tree, which is every packet filed before
/// backlog 10b07b73.
pub(crate) const TENANT_REPO_KEY: &str = "tenant_repo";

/// The run-packet key a tenant run records the ref it branched from
/// under — the instance's `tenant_ref`, which its branch must not be.
pub(crate) const TENANT_REF_KEY: &str = "tenant_ref";

/// The run-packet key the copied `boss tenant check` receipt rides
/// under, with the branch and the sha it vouches for (6a34e9bc).
pub(crate) const TENANT_RECEIPT_KEY: &str = "tenant_receipt";

/// The profile a tenant car is built by (design fd8b5143, backlog
/// 6a34e9bc): its document, `infra/platform/documents/tenant-builder-
/// rules.md`, declares the `tenant` lane.
pub(crate) const TENANT_BUILDER_PROFILE: &str = "tenant-builder";

/// Where a run builds, as THE VENUE DOOR decides it: the profile it is
/// briefed under, and the instance's tenant source when the deliverable
/// is a tenant repo rather than this tree.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Venue {
    pub profile: String,
    pub tenant: Option<crate::brief::TenantSource>,
}

/// THE VENUE DOOR (backlog 10b07b73; the tenant lane, design fd8b5143,
/// backlog 6a34e9bc). Which profile a run is briefed under, given where
/// the packet says its deliverable lives — or the refusal, naming why.
///
/// WHY IT REFUSED. Measured 2026-09-22: a builder dispatched at
/// 86f32b7d, whose deliverable was registry data in the tenant repo,
/// was handed a worktree of THIS tree and a brief that was entirely this
/// tree's gate — uid, cargo bound, phases, `boss gate`, the park flags,
/// the forge probe. It built in the tenant repo by hand and then could
/// not end: `reported` opens on a gate's green and a tenant car has no
/// gate, so the run aged into `died` with its work pushed. From
/// 10b07b73 such a packet was refused before the claim — and since no
/// profile built tenant work, it ran twice more (4c158269, ed63e78b)
/// and landed nothing.
///
/// WHAT IT DOES NOW. A car-lane block on a packet declaring a tenant
/// repo is briefed as [`TENANT_BUILDER_PROFILE`], in the `tenant` lane:
/// a worktree of the tenant repo, `boss tenant check` for its receipt,
/// and a run that ends `delivered` on that receipt instead of on a gate
/// that does not exist. The car lane is otherwise unchanged. The repo
/// must be one an instance SERVES (`tenant_repo` in
/// infra/cluster/instances.toml): that is where tenant main is, and the
/// only route onto it is `merge-tenant-main`, so a repo no instance
/// declares has nowhere to land and is refused. A `tenant`-lane block
/// (a step that routes tenant work by declaration) needs the packet to
/// name its repo; a `step`-lane profile ships no car, so where the
/// deliverable lives is not its question and it is admitted as before.
///
/// A declaration that is present but not a repo name is refused, never
/// read as absent: a door that cannot read its input and opens anyway
/// is a clean door that never looked (7b7e0529). A JSON null is the
/// metadata PATCH's deletion, so it is read as no declaration.
pub(crate) fn venue(
    short: &str,
    slug: &str,
    profile: &str,
    lane: &str,
    job: &Value,
    sources: &[crate::brief::TenantSource],
) -> std::result::Result<Venue, String> {
    use crate::brief::{INSTANCES, LANE_CAR, LANE_TENANT};
    let this_tree = Venue {
        profile: profile.to_string(),
        tenant: None,
    };
    if lane != LANE_CAR && lane != LANE_TENANT {
        return Ok(this_tree);
    }
    let served = || {
        let repos: Vec<&str> = sources.iter().map(|s| s.repo.as_str()).collect();
        if repos.is_empty() {
            "none".to_string()
        } else {
            repos.join(", ")
        }
    };
    let declared = job
        .get("metadata")
        .and_then(|m| m.get(TENANT_REPO_KEY))
        .filter(|v| !v.is_null());
    let repo = match declared {
        None if lane == LANE_TENANT => {
            return Err(format!(
                "`{slug}` dispatches profile `{profile}`, briefed in the `tenant` lane, and packet \
                 {short} declares no metadata.{TENANT_REPO_KEY} — nothing claimed, nothing filed. \
                 Set it to the repo the deliverable lives in, one {INSTANCES} serves: {}.",
                served()
            ));
        }
        None => return Ok(this_tree),
        Some(v) => match v.as_str().map(str::trim).filter(|r| !r.is_empty()) {
            Some(r) => r,
            None => {
                return Err(format!(
                    "packet {short}'s metadata.{TENANT_REPO_KEY} cannot be read as a repository \
                     name (it is {v}) — nothing claimed, nothing filed. Set it to the repo the \
                     deliverable lives in (one {INSTANCES} serves: {}), or delete it (PATCH the \
                     key to null) if the change is in this tree.",
                    served()
                ));
            }
        },
    };
    let Some(source) = sources.iter().find(|s| s.repo == repo) else {
        return Err(format!(
            "packet {short}'s deliverable is in {repo} (metadata.{TENANT_REPO_KEY}), and no \
             instance in {INSTANCES} serves that repo — nothing claimed, nothing filed.\n  A \
             tenant car lands on an instance's tenant main through merge-tenant-main, so a repo \
             no instance declares has nowhere to land. Served: {}. Correct the declaration, or \
             delete it (PATCH it to null) if the change is in this tree.",
            served()
        ));
    };
    Ok(Venue {
        profile: if lane == LANE_CAR {
            TENANT_BUILDER_PROFILE.to_string()
        } else {
            profile.to_string()
        },
        tenant: Some(source.clone()),
    })
}

/// [`venue`] over the checkout in `repo`: the lane `profile`'s document
/// declares and the tenant sources the instances file names. The ONE
/// reader `boss dispatch` and `boss brief` both ask, so a packet a human
/// briefs is rendered in the lane the agent will be (CLAUDE.md 9a; the
/// same promise `dispatch::settings_for` keeps for the block).
///
/// The instances file is read only when a repo could matter, so a
/// packet declaring none costs one lane read. The profile the venue
/// CHOSE must be served in the tenant lane here: a missing document
/// would brief it in the car lane with none of its rules, which is the
/// failure the door exists to end.
pub(crate) fn venue_in(repo: &Path, job: &Value, slug: &str, profile: &str) -> Result<Venue> {
    let short = crate::envelope::job_id(job)
        .map(|id| &id[..8.min(id.len())])
        .unwrap_or("?");
    let lane = crate::documents::lane(repo, profile)?;
    let declares_repo = job
        .get("metadata")
        .and_then(|m| m.get(TENANT_REPO_KEY))
        .is_some();
    let sources = if declares_repo || lane == crate::brief::LANE_TENANT {
        let path = repo.join(crate::brief::INSTANCES);
        crate::brief::tenant_sources(
            &std::fs::read_to_string(&path)
                .with_context(|| format!("reading {} for the tenant repos", path.display()))?,
        )
    } else {
        Vec::new()
    };
    let chosen =
        venue(short, slug, profile, &lane, job, &sources).map_err(|e| anyhow::anyhow!("{e}"))?;
    if chosen.profile != profile {
        let served_in = crate::documents::lane(repo, &chosen.profile)?;
        if served_in != crate::brief::LANE_TENANT {
            bail!(
                "packet {short}'s deliverable is a tenant repo, and profile `{}` — the one that \
                 builds there — is briefed in the `{served_in}` lane here, not `tenant`: {} is \
                 missing or wrong in this checkout. Nothing claimed, nothing filed.",
                chosen.profile,
                crate::documents::path_for(&chosen.profile)
            );
        }
    }
    Ok(chosen)
}

/// The jobs API path the instance answers its edit level on.
pub(crate) const EDIT_LEVEL_PATH: &str = "/api/tenant/edit-level";

/// The instance's declared edit level: `Some(tier)` when it declares
/// one, `None` when it declares none (`null`) — or when the instance
/// has no level door at all (404, a server from before a479faf7):
/// no level is no door, never a level that admits nothing. Anything
/// else is an error, because a door that cannot read the level must
/// not open a run.
pub(crate) async fn edit_level_at(
    http: &crate::machine_http::MachineClient,
    base: &str,
) -> Result<Option<String>> {
    let url = format!("{base}{EDIT_LEVEL_PATH}");
    // Waits out a jobs-API roll (backlog 034002b3), like every verb.
    let resp = crate::train::send_through_a_roll(
        &format!("reading the instance's edit level at {url}"),
        || http.get(&url),
    )
    .await?;
    let status = resp.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        eprintln!(
            "boss dispatch: {url} answered 404 — this instance has no edit-level door, so no \
             level is enforced"
        );
        return Ok(None);
    }
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        bail!(
            "reading the instance's edit level: {url} -> {status}: {}",
            body.trim()
        );
    }
    let v: Value = serde_json::from_str(&body).with_context(|| {
        format!("the edit-level door at {url} answered something other than JSON")
    })?;
    Ok(v.get("edit_level")
        .and_then(Value::as_str)
        .map(str::to_string))
}

/// THE HOSTING DOOR, the dispatch half (a479faf7; design 01c3cc3f
/// reader 3; the gate half is infra/lint/a-car-stays-under-the-edit-level.sh
/// and both read the one predicate, `boss_core::tiers`). The refusal
/// for a declared scope above the level, or `None` when it is
/// admitted. A level the map does not name is a refusal too: the
/// manifest is wrong, and a run must not open on a guess.
pub(crate) fn level_refusal(
    short: &str,
    slug: &str,
    level: &str,
    paths: &[String],
) -> Option<String> {
    let map = match boss_core::tiers::tier_map() {
        Ok(m) => m,
        Err(e) => {
            return Some(format!(
                "the tier map this binary carries does not parse: {e}"
            ));
        }
    };
    let above = match map.first_above(level, paths.iter().map(String::as_str)) {
        Ok(a) => a?,
        Err(e) => {
            return Some(format!(
                "this instance's manifest declares an edit level the tier map does not know — {e}"
            ));
        }
    };
    Some(format!(
        "packet {short}'s `{slug}` declares a change this instance's edit level does not admit: \
         {}. Raise the level in the tenant's manifest \
         ([meta] edit_level) or narrow the packet's metadata.{PATHS_KEY}",
        map.level_refusal(level, &above)
    ))
}

/// The run packet's body, through the one envelope every filing verb
/// uses. `brief` begins as the exact prose. Before admission, an oversized
/// body retains that prose as a verified attachment and records its reference
/// instead; the printed and handed prompt remains complete (c495addb).
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_body(
    packet_id: &str,
    packet_title: &str,
    step_slug: &str,
    agent: &str,
    settings: &Settings,
    host: &str,
    brief: &str,
    owner: &str,
) -> Value {
    crate::job::envelope(
        RUN_KIND,
        &format!("{} run: {packet_title}", settings.profile),
        None,
        None,
        owner,
        Some(json!({
            "packet": packet_id,
            "step": step_slug,
            "agent": agent,
            "profile": settings.profile,
            "model": settings.model,
            "budget_usd": settings.budget_usd,
            "effort": settings.effort,
            // No `worktree` (backlog a3355e14): this verb runs in the
            // DISPATCHER's session, so its cwd is not where the run is
            // built. The builder's gate stamps its own worktree, and
            // the green carries it onto `building` as
            // `gate_run.worktree`.
            "host": host,
            "brief": brief,
        })),
    )
}

/// The `briefed` completion's field, for the step merge door — only the
/// field, since the door keeps every key the step already holds.
///
/// A RUN STEP COMPLETES AS TWO WRITES (backlog e39a9d2a, stage 2 of
/// design 93d2bddb): its fields through `PATCH …/steps/{id}/metadata`,
/// then [`completed`] alone through the step PUT. `briefed` and
/// `reported` were each one PUT of `{status, metadata}`, the metadata a
/// read-merge-write of the step. Correct under the live rule (the PUT
/// refuses only a body that OMITS a stored key), but David's decided end
/// state refuses ANY metadata body, and the merge door is one
/// transaction against the row as it stands, so it cannot drop a key a
/// concurrent writer added after the read. Merge FIRST: a required-at-
/// done field (`reported`'s `summary`) is validated when the step flips.
pub(crate) fn briefed_writes(prompt_bytes: usize) -> Value {
    json!({ "prompt_bytes": prompt_bytes.to_string() })
}

/// How many times `briefed`'s field is written before a read-back that
/// still misses it is refused: the write, and one more (backlog
/// e381689d). A lost write is a race, so the second lands; a second
/// miss is no longer a race and is not retried into silence.
pub(crate) const BRIEFED_ATTEMPTS: usize = 2;

/// How many times `briefed`'s status-only completion is sent while each
/// answer is the named step race (`step_changed`, which writes nothing).
/// One retry was the bound until run ea76e79f (2026-10-10, backlog
/// deba68e8) lost the race TWICE and was left at briefed=ready with its
/// prompt printed — unstartable, so its reviewer's `--started` was
/// refused. The completion is idempotent (same status, same
/// prompt_bytes), so a few more re-read-then-send attempts cost nothing;
/// a bound still holds, because a race that never ends is not a race.
pub(crate) const BRIEFED_COMPLETE_ATTEMPTS: usize = 4;

/// What a refusal inside [`hand_over`] leaves of the run it filed — ONE
/// answer, read by the refusal that is written and by the caller that
/// acts on it (backlog f843a0c9). Before, the caller decided to end the
/// run while the `briefed` refusals, written without that answer, still
/// told the reader to finish it, and `end_unhanded_run` persisted that
/// advice as the run's `ended_at_dispatch.why` and the step's
/// `released.why` — a record saying the opposite of what happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunAfterRefusal {
    /// The run stays open to be finished: a printed prompt names it (a
    /// fresh dispatch would orphan it, e381689d / deba68e8).
    KeptToFinish,
    /// The run is ended and its claim released ([`end_unhanded_run`]):
    /// no executor holds the prompt — a printed dispatch that has not
    /// printed it yet, a launch, whose executor is the process this verb
    /// starts only on success, or a handed prompt, whose Agent call the
    /// hook denies before it ends the run ([`HandedRefusal`], design
    /// 11b9d856).
    Ended,
}

/// Which [`RunAfterRefusal`] a refusal in [`hand_over`] leaves, from
/// where the brief came from, whether the prompt reached stdout, and
/// whether this is a launch (backlog f8bed383).
pub(crate) fn run_after_refusal(
    source: BriefSource<'_>,
    printed: bool,
    launching: bool,
) -> RunAfterRefusal {
    match source {
        BriefSource::Rendered if printed && !launching => RunAfterRefusal::KeptToFinish,
        BriefSource::Rendered | BriefSource::Handed { .. } => RunAfterRefusal::Ended,
    }
}

/// The refusal when `briefed`'s field does not read back after
/// [`BRIEFED_ATTEMPTS`] writes that each answered success. It names the
/// run, the step and what the step holds instead. `briefed` is left
/// open: the completion was not sent. A run KEPT to finish is also told
/// the two writes that finish THIS run — the prompt already printed
/// names this run's id, so a fresh dispatch would orphan it; a run the
/// verb ENDS is told nothing to finish (backlog f843a0c9).
pub(crate) fn briefed_unheld_refusal(
    run_id: &str,
    briefed_id: &str,
    writes: &Value,
    report: &str,
    after: RunAfterRefusal,
) -> String {
    let refused = format!(
        "run {} is filed and its step claimed, but its `briefed` step does not hold \
         prompt_bytes after {BRIEFED_ATTEMPTS} writes that each answered success — refusing \
         to complete it over a record it does not hold (backlog e381689d):\n{report}",
        &run_id[..8.min(run_id.len())],
    );
    match after {
        RunAfterRefusal::KeptToFinish => format!(
            "{refused}`briefed` is left open. To finish this run, record the field and then the \
             status:\n  \
             boss-api PATCH /api/jobs/{run_id}/steps/{briefed_id}/metadata  body {writes}\n  \
             boss-api PUT /api/jobs/{run_id}/steps/{briefed_id}  body {{\"status\":\"completed\"}}"
        ),
        RunAfterRefusal::Ended => {
            format!("{refused}`briefed` was not completed, so no executor could start the run")
        }
    }
}

/// The context on a `briefed` completion that did not land: `building`
/// opens only when `briefed` completes, so the executor's `--started`
/// would be refused. A run KEPT to finish — its printed prompt names it —
/// is told loudly, with the one command that finishes THIS run (backlog
/// deba68e8 — on ea76e79f the coordinator had to work it out by hand); a
/// run the verb ENDS is told nothing to finish (backlog f843a0c9).
pub(crate) fn briefed_not_startable(
    run_id: &str,
    prompt_bytes: usize,
    attempts: usize,
    after: RunAfterRefusal,
) -> String {
    match after {
        RunAfterRefusal::KeptToFinish => format!(
            "completing the run's briefed step (after {attempts} attempt(s)): run {run_id} is \
             NOT startable — its prompt is printed but `briefed` is still open, so the \
             executor's `--started` will be refused. Finish THIS run (do not dispatch again; the \
             printed prompt names it):\n  boss step complete {run_id} --step briefed --field \
             prompt_bytes={prompt_bytes}"
        ),
        RunAfterRefusal::Ended => format!(
            "completing the run's briefed step (after {attempts} attempt(s)): run {run_id}'s \
             `briefed` did not complete, so no executor could start the run"
        ),
    }
}

/// The test stubs' step merge door, as the jobs API's: `body`'s keys land
/// on the step `path` names in the filed run. ONE copy for every stub
/// that serves a dispatch, because dispatch reads `briefed`'s field back
/// before completing it (backlog e381689d) and a stub that answered 204
/// and stored nothing would be refused exactly as run 6b6fe011 now is. A
/// path naming no step of `run_id` changes nothing.
#[cfg(test)]
pub(crate) fn stub_merge(
    run: &std::sync::Mutex<Option<Value>>,
    run_id: &str,
    path: &str,
    body: &Value,
) {
    let Ok(mut guard) = run.lock() else {
        return;
    };
    let Some(filed) = guard.as_mut() else {
        return;
    };
    let Some(sid) = path
        .strip_prefix(&format!("/api/jobs/{run_id}/steps/"))
        .map(|rest| rest.trim_end_matches("/metadata"))
    else {
        return;
    };
    for step in filed["steps"].as_array_mut().into_iter().flatten() {
        if step["id"] == sid
            && let (Some(md), Some(sent)) = (step["metadata"].as_object_mut(), body.as_object())
        {
            for (k, v) in sent {
                md.insert(k.clone(), v.clone());
            }
        }
    }
}

/// The test stubs' first-record door, as the jobs API's
/// (`POST /api/jobs/{run}/steps/{step}/metadata/records`): the FIRST
/// write of a key lands on the step and answers `recorded`; the same
/// value again answers `replayed`; another value is a 409 and changes
/// nothing (backlog e6b05dd6). A path naming no step of `run_id` is a
/// 404.
#[cfg(test)]
pub(crate) fn stub_record(
    run: &std::sync::Mutex<Option<Value>>,
    run_id: &str,
    path: &str,
    body: &Value,
) -> (&'static str, String) {
    let not_found = ("404 Not Found", "step not found".to_string());
    let Some(sid) = path
        .strip_prefix(&format!("/api/jobs/{run_id}/steps/"))
        .and_then(|rest| rest.strip_suffix("/metadata/records"))
    else {
        return not_found;
    };
    let (Some(key), Some(value)) = (body["key"].as_str(), body.get("value")) else {
        return ("422 Unprocessable Entity", "key and value".to_string());
    };
    let Ok(mut guard) = run.lock() else {
        return not_found;
    };
    let Some(step) = guard
        .as_mut()
        .and_then(|filed| filed["steps"].as_array_mut())
        .and_then(|steps| steps.iter_mut().find(|s| s["id"] == sid))
    else {
        return not_found;
    };
    match step["metadata"].get(key) {
        Some(held) if held == value => ("200 OK", json!({ "result": "replayed" }).to_string()),
        Some(_) => (
            "409 Conflict",
            json!({ "result": "conflict", "record": { "key": key } }).to_string(),
        ),
        None => {
            step["metadata"][key] = value.clone();
            ("201 Created", json!({ "result": "recorded" }).to_string())
        }
    }
}

/// The second write of a run step's completion: the status alone, so
/// the PUT carries no metadata to replace or drop.
pub(crate) fn completed() -> Value {
    json!({ "status": "completed" })
}

/// The agent definition a run's declared effort selects — the one
/// mapping, in `boss_jobs::agent_spec`, never a name spelled here.
pub(crate) fn subagent_type(settings: &Settings) -> String {
    boss_jobs::agent_spec::definition_name(&settings.effort)
}

/// The definition in THIS checkout, or `None` when the file is not
/// there. Named after the file it reads: a definition the harness
/// cannot load is a `subagent_type` that fails the call, so the hook
/// names one only when the tree holds it.
pub(crate) fn definition_in(repo: &Path, settings: &Settings) -> Option<String> {
    let name = subagent_type(settings);
    let path = repo
        .join(boss_jobs::agent_spec::DEFINITIONS_DIR)
        .join(format!("{name}.md"));
    path.is_file().then_some(name)
}

/// Check the actual selected definition before a hook claims work. This
/// proves compatible configured controls, not an authenticated runtime receipt.
fn hook_definition_compatibility(repo: &Path, settings: &Settings) -> Result<()> {
    let Some(name) = definition_in(repo, settings) else {
        return Ok(());
    };
    let path = repo
        .join(boss_jobs::agent_spec::DEFINITIONS_DIR)
        .join(format!("{name}.md"));
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let mut lines = text.lines();
    if lines.next() != Some("---") {
        bail!("{name}: missing definition frontmatter");
    }
    let mut model = None;
    let mut effort = None;
    let mut closed = false;
    for line in lines {
        if line == "---" {
            closed = true;
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            let target = match key.trim() {
                "model" => Some(&mut model),
                "effort" => Some(&mut effort),
                _ => None,
            };
            if let Some(target) = target
                && target.replace(value.trim()).is_some()
            {
                bail!("{name}: duplicate {key} control");
            }
        }
    }
    let configured_model = settings
        .model
        .strip_prefix("claude-")
        .unwrap_or(&settings.model);
    if !closed
        || model != Some(boss_jobs::agent_spec::DEFINITION_MODEL)
        || effort != Some(settings.effort.as_str())
        || !(configured_model == boss_jobs::agent_spec::DEFINITION_MODEL
            || configured_model
                .starts_with(&format!("{}-", boss_jobs::agent_spec::DEFINITION_MODEL)))
    {
        bail!(
            "{name}: definition model/effort controls cannot execute declared model `{}` at effort `{}`; use a compatible registered launcher; nothing claimed, nothing filed",
            settings.model,
            settings.effort
        );
    }
    Ok(())
}

/// THE UNHELD-REVIEW DOOR (review 0545d1b1 of car bc9ef34f,
/// 2026-09-30). Every car's `review` step carries the reviewer block
/// once ship-a-change declares it, held or not, and an unheld car
/// boards on dock depth within minutes. A reviewer dispatched there
/// spends a run on a verdict nothing waits for and holds a step the
/// conductor is about to complete, so the step is refused before the
/// claim unless its hold marker is set — read by
/// `boss_jobs::stranded::marked`, the one definition the dock and
/// the loading-dock station share.
///
/// WHERE IT POINTS (backlog c851ed24, review fe7b1b1e F4). Since option
/// A (bd331d38) an unheld car's review is owed AFTER it lands, on its
/// `landed-review` step, and a change that needs one BEFORE boarding is
/// a trust boundary whose item is marked (`boss mark`) — `boss gate`
/// refuses a `--hold` no rule requires. The refusal said "hold the car
/// first (boss hold)" until then, the opposite of coordinator rule 3.
pub(crate) fn unheld_review_refusal(kind: &str, slug: &str, step: &Value) -> Option<String> {
    boss_jobs::car::is_unheld_preboarding_review(
        kind,
        Some(slug),
        step.get("metadata").unwrap_or(&Value::Null),
    )
    .then(|| {
        format!(
            "step `{slug}` of this car carries no hold, so no adversarial review waits on it — \
             an unheld car boards on its green, and a reviewer claimed here would hold the step \
             the conductor completes at boarding. Its review is owed AFTER it lands: once it \
             has, dispatch `boss dispatch <car> --step {}`. A change that must be reviewed \
             BEFORE it boards is a trust boundary: mark its item (`boss mark <item> \
             --trust-boundary <area> --trust-reason '<why>'`) and re-gate, and the gate holds \
             the car; nothing claimed, nothing filed",
            boss_jobs::car::LANDED_REVIEW_SLUG
        )
    })
}

/// A review the car's head already holds: the run its review step was
/// last dispatched to, the head it read — which is the head the hold
/// still stands at — and what it decided there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Decided {
    pub review: String,
    pub head: String,
    pub verdict: String,
    pub findings: String,
}

impl Decided {
    /// What a forced re-review records on its run: the review it
    /// overrides. The findings stay on that run, the one place they are
    /// written.
    fn record(&self) -> Value {
        json!({ "review": self.review, "head": self.head, "verdict": self.verdict })
    }
}

/// PURE: the head a review of `car` is read against by the repair door
/// and the decided-review door, with the words that say where it came
/// from. ONE READING FOR BOTH DOORS, as [`review_of_this_car`] is.
///
/// The hold's own head ([`boss_jobs::car::HOLD_SHA`]) when it records
/// one — every green refresh carries a review hold to the green's head
/// (`boss_jobs::car::regate` hands each refresh door that write beside
/// the receipt; `boss park`'s did not until backlog 34d62912), so it is
/// the head the car now stands at. A hold bound to NO head — a
/// person's `boss hold`, a red-train hold, an unread diff — has nothing
/// there, and is deliberately left so: binding it would make it a hold a
/// reviewer's release could lift, where only a person should
/// (`boss_jobs::car::hold_as_judged`, `hold_follows_head`). For that hold
/// the head is the one the car's current green vouches for
/// (`car::select_receipt`: the re-gate's receipt first, else the gate
/// step's), which is where a CHANGES verdict on it was read.
///
/// Measured 2026-11-17 (backlog 6b7ce015): car fdbe18aa, hand-held by
/// `boss hold`, its review d1581351 CHANGES at its gated head 1540aaf4,
/// and `boss dispatch 82007279` refused the repair ("ALREADY A CAR")
/// because the hold recorded no head — `--force` was the only road. What
/// this admits is a builder run on a car that stays held until a person
/// lifts the hold, never a boarding, so reading the green's head here
/// widens nothing a release reads. The repair door reads the twice-read
/// forge head only for an unbound car whose verdict names some other
/// head than this, or when this is `None` — never in place of it (review
/// d109ceeb N-B1).
fn review_head(car: &Value) -> Option<(String, &'static str)> {
    if let Some(held_at) = boss_jobs::car_release::hold_sha(car) {
        return Some((held_at.to_string(), "hold now stands at"));
    }
    boss_jobs::car::select_receipt(car)
        .as_ref()
        .and_then(|r| r.get("head"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .map(|h| {
            (
                h.to_string(),
                "hold names no head, and its green vouches for",
            )
        })
}

/// PURE: has `car`'s review already been DECIDED at the head its hold
/// stands at, by `run` — the reviewer its review step names? (backlog
/// 80d1c8f5). Measured 2026-10-18: review a0c2fb5f asked for CHANGES on
/// car d94dbcc9 at head 215460a2, and a second reviewer, f47ce7de, was
/// dispatched at that same head and spent ~123k tokens confirming the
/// same blocking finding; nothing in the verb refused it.
///
/// The facts are the ones the repair door reads, from the one predicate
/// both doors share ([`review_of_this_car`]): the run is the step's
/// newest `agent_run`, an agent-run that did not build the car, opened on
/// this car's review when it says where it was opened, recording a
/// verdict OF THIS CAR — here, at exactly the hold's head. The auto-park
/// handler moves the hold's head on every held re-gate, so a repaired car
/// stands at a head no reviewer has read and is `None` here: a moved head
/// is a fresh review. Any fact that fails is `None` — the dispatch
/// proceeds as before, because this door only refuses a review that is
/// provably already done.
///
/// A RELEASE is decided only while it is still OWED: when the review step
/// already records a release by this same review, that release was spent
/// and the hold over it was placed after it — the conductor's failed
/// boarding check re-holds the car at the release head asking for a
/// fresh review — so this is `None` and the fresh review is admitted
/// (review b01eec95 B1). Refusing it named `boss release --review` for a
/// release the release door refuses (`released_already`), and the two
/// doors pointed at each other. The id compares without case, as that
/// door's does. A CHANGES verdict never writes a release, so it needs no
/// such guard.
///
/// And only while the step still NAMES its run: a RELEASE whose claim
/// `boss step release` freed is owed a fresh review, where a freed CHANGES
/// stays decided ([`boss_jobs::car_release::verdict_stands`], backlog
/// 1f3f000d).
pub(crate) fn review_already_decided(car: &Value, run: &Value) -> Option<Decided> {
    use boss_jobs::car_release as cr;
    fn s<'a>(v: &'a Value, p: &str) -> &'a str {
        v.pointer(p).and_then(Value::as_str).unwrap_or("").trim()
    }
    let recorded = review_of_this_car(car, run).ok()?;
    let run_id = s(run, "/id");
    let verdict = s(recorded, "/verdict");
    // Repair may read an earlier standing verdict (6ba6bb80), but this
    // door judges only one the review step still stands on.
    if !cr::verdict_stands(car, run_id, verdict) {
        return None;
    }
    let (head, _) = review_head(car)?;
    let head = head.as_str();
    let spent = verdict == cr::RELEASE
        && crate::review_verdict::release_on(car)
            .is_some_and(|r| r.review.trim().eq_ignore_ascii_case(run_id));
    (cr::VERDICTS.contains(&verdict) && s(recorded, "/reviewed_sha") == head && !spent).then(|| {
        Decided {
            review: run_id.to_string(),
            head: head.to_string(),
            verdict: verdict.to_string(),
            findings: s(recorded, "/findings").to_string(),
        }
    })
}

/// The refusal for a review dispatched at a head [`review_already_decided`]
/// found decided: which review, at which head, and what is owed instead —
/// runnable as printed: the repair dispatch names the car's own item and
/// the re-gate's `--hold` carries the hold's own reason, since `boss gate
/// --hold` takes one (review b01eec95 N1).
pub(crate) fn decided_review_refusal(car: &Value, d: &Decided) -> String {
    let at = |p: &str| car.pointer(p).and_then(Value::as_str).unwrap_or("").trim();
    let car_id = at("/id");
    let car_short = &car_id[..car_id.len().min(8)];
    let head = &d.head[..d.head.len().min(12)];
    let owed = if d.verdict == boss_jobs::car_release::RELEASE {
        format!(
            "It RELEASED the car there, so the review is decided and what is owed is the \
             release: `boss release {car_short} --review {}`.",
            d.review
        )
    } else {
        let item = at(&format!("/metadata/{}", boss_jobs::car::BACKLOG_ITEM));
        let repair = if item.is_empty() {
            "`boss dispatch <the item this car answers>`".to_string()
        } else {
            format!("`boss dispatch {}`", &item[..item.len().min(8)])
        };
        let reason = boss_jobs::car_release::review_step(car)
            .and_then(|s| s.pointer("/metadata/hold"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .unwrap_or("<what it waits for>");
        format!(
            "It asked for CHANGES there, and the rework it asked for is:\n\n{}\n\n  \
             Repair the car on its own branch ({repair} dispatches the repair) and re-gate it \
             with its park flags and --hold '{}'; the moved head is a fresh review.",
            d.findings,
            reason.replace('\'', r"'\''")
        )
    };
    format!(
        "car {car_short}'s review is already decided at its head {head}: review run {} judged \
         {:?} at exactly the head the hold stands at, and the head has not moved, so a reviewer \
         dispatched now re-judges the same tree (backlog 80d1c8f5).\n  {owed}\n  To review this \
         head again anyway, `boss dispatch {car_short} --step {} --force`, which records the \
         override on the run as `rereview`.",
        d.review,
        d.verdict,
        boss_jobs::car::REVIEW_SLUG
    )
}

/// Whether a run gets a git worktree of its own — decided by the LANE
/// its profile's document declares, never typed on the Agent call
/// (backlog 65cea113, 2026-09-23).
///
/// WHY THE LANE. A `car`-lane profile ships a branch, and two builders
/// in one tree collide, so it is isolated. A `step`-lane profile ships
/// no car — the analyst rules open with "No worktree, no branch, no
/// gate" — and yet every analyst ran worktree-isolated, because that
/// was whatever the operator typed. Isolation is not free: the
/// harness then refuses any command it cannot show stays inside the
/// tree — every heredoc, `mkdir -p … && cat > … <<EOF` into the
/// scratchpad, a `python3 -` reading stdin — none of which touches
/// git. The page-march pilot (run d5e0f287) measured that at about
/// three times the tool calls for one read-only run, on a march that
/// queues ~94 of them. Same shape as the effort (e720dd00): the
/// declaration was a noun on the packet and the control was set by
/// hand, so the declaration now sets the control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Isolation {
    /// A git worktree of the run's own — `isolation: "worktree"`.
    Worktree,
    /// The dispatching session's own directory — no `isolation` key.
    Shared,
}

impl Isolation {
    /// The isolation a lane asks for: the car lane builds a branch in
    /// a tree of its own; every other lane builds nothing in THIS tree.
    /// A tenant builder does build a branch — of the tenant repo, in a
    /// worktree its rules have it add from that repo's checkout — so a
    /// worktree of this one would only hold its session somewhere it
    /// must not write (6a34e9bc).
    pub(crate) fn for_lane(lane: &str) -> Self {
        if lane == crate::brief::LANE_CAR {
            Self::Worktree
        } else {
            Self::Shared
        }
    }

    /// [`Self::for_lane`] of the lane `profile`'s document declares in
    /// `repo` — the one reader, [`crate::documents::lane`], so a
    /// profile with no document is isolated as the car lane it is
    /// briefed under.
    pub(crate) fn for_profile(repo: &Path, profile: &str) -> Result<Self> {
        crate::documents::lane(repo, profile).map(|lane| Self::for_lane(&lane))
    }
}

/// Requested isolation; only the owning harness receipt proves it was applied.
pub(crate) fn isolation_line(isolation: Isolation) -> String {
    match isolation {
        Isolation::Worktree => "Requested isolation: worktree — this profile ships a car and must \
             build in its own locked git worktree. For Claude Code, the PreToolUse hook requests \
             worktree isolation on the Agent call. Other harnesses must use their supported \
             isolation control; this printed brief does not prove it was applied."
            .to_string(),
        Isolation::Shared => {
            "Requested isolation: shared — this profile builds no source in this BOSS checkout \
             (65cea113). A tenant builder builds source in its tenant repository, in the locked \
             worktree required by its profile. \
             For Claude Code, the PreToolUse hook omits worktree isolation on the Agent call. \
             This printed brief does not establish the actual harness or isolation."
                .to_string()
        }
    }
}

/// Where `session-start.sh` left the list of definitions THIS session
/// loaded — the one moment Claude Code reads the directory.
pub(crate) const SESSION_DEFINITIONS_ENV: &str = "BOSS_SESSION_AGENT_DEFINITIONS";

/// The declarable definitions this checkout holds that the session did
/// not load (backlog e1c4dc93). Claude Code reads
/// [`boss_jobs::agent_spec::DEFINITIONS_DIR`] ONCE, at session start;
/// one that arrives after — the car that added them, an hourly
/// fast-forward of the pod's checkout — is on disk and unknown to the
/// running session, so naming it is an immediate `Agent type
/// 'effort-high' not found`. Pure: both lists are the caller's.
pub(crate) fn unloaded(on_disk: &[String], loaded: &[String]) -> Vec<String> {
    boss_jobs::agent_spec::Effort::ALL
        .iter()
        .map(|e| boss_jobs::agent_spec::definition_name(e.as_str()))
        .filter(|name| on_disk.iter().any(|d| d == name) && !loaded.iter().any(|l| l == name))
        .collect()
}

/// [`unloaded`] against this checkout and the session's snapshot. No
/// snapshot — a session that started before the hook wrote one, or a
/// `boss dispatch` run by hand — means nothing is KNOWN about what the
/// session loaded, and an unknown is never a refusal.
pub(crate) fn unloaded_for_session(repo: &Path, snapshot: Option<&Path>) -> Vec<String> {
    let Some(snapshot) = snapshot else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(snapshot) else {
        return Vec::new();
    };
    let loaded: Vec<String> = text.split_whitespace().map(str::to_string).collect();
    let dir = repo.join(boss_jobs::agent_spec::DEFINITIONS_DIR);
    let on_disk: Vec<String> = boss_jobs::agent_spec::Effort::ALL
        .iter()
        .map(|e| boss_jobs::agent_spec::definition_name(e.as_str()))
        .filter(|name| dir.join(format!("{name}.md")).is_file())
        .collect();
    unloaded(&on_disk, &loaded)
}

/// Where an analyst's run ends, said in its brief (backlog 5ad1a4ed):
/// it has no gate, so "a green lands it" is not its ending.
pub(crate) const ANALYST_ENDING: &str =
    "As an analyst, your run ends at the record of the step you were dispatched to";

/// The last part of the prompt: the run's id, and the one export that
/// ties the gate the builder launches back to it.
/// `isolation` is `None` when the profile's lane could not be read:
/// the section then names none, and the call keeps the caller's own.
pub(crate) fn run_section(
    run_id: &str,
    settings: &Settings,
    isolation: Option<Isolation>,
) -> String {
    let isolation = isolation
        .map(|i| format!("{}\n", isolation_line(i)))
        .unwrap_or_default();
    let ending = if settings.profile == "analyst" {
        format!(
            "{ANALYST_ENDING} (for a triage, the `boss triage` that records the route): its \
             completion ends `building` as delivered and frees the run's robot slot, and `boss \
             dispatch {run_id} --report --summary-file <file>` lands the run, ending `building` \
             itself if nothing has yet.\n"
        )
    } else {
        String::new()
    };
    format!(
        "== THE RUN ==\n\n\
         Your run is agent-run {run_id} (profile `{}`, requested model {}, declared budget ${}, requested effort {}).\n\
         {}\n\
         Before `boss gate`, in the shell you gate from: export {}={run_id}\n\
         The gate-run then records this run, and a green lands it by itself.\n\
         {ending}{}\n{}\n{}\n{isolation}",
        settings.profile,
        settings.model,
        settings.budget_usd,
        settings.effort,
        marker_line(run_id),
        crate::gate::AGENT_RUN_ENV,
        working_dir_line(run_id),
        budget_line(settings.budget_usd),
        effort_line(settings),
    )
}

/// WHERE THIS RUN BEGINS IN A SHARED TRANSCRIPT (backlog 11a0998a). The
/// marker is read back by the report's meter
/// (`transcript_usage::markers`): the instant this line ARRIVED in the
/// agent's transcript — the prompt itself, or the tool result of reading
/// a prompt file or running the claim — is where the run's turns begin,
/// and the next run's marker is where they end. Without it a batch the
/// parent reported after one handback billed its first run the whole
/// transcript and every other run zero. The instruction rides with the
/// marker because the split is only as true as the moment the prompt is
/// read: a batch agent that reads every prompt up front gives every run
/// but the last nothing.
pub(crate) fn marker_line(run_id: &str) -> String {
    format!(
        "{} — if one session runs several runs, read each run's prompt when you START that \
         run, not all of them up front. When a supported native adapter supplies verified usage, \
         these markers delimit transcript attribution. A printed marker supplies no usage or spend.",
        crate::transcript_usage::marker(run_id)
    )
}

/// How every rules document refers to the directory
/// [`working_dir_line`] names — one phrase, so a document cannot point
/// at a place the prompt never names (pinned in `documents`).
pub(crate) const WORKING_DIR_REFERENCE: &str = "working directory THE RUN names";

/// The run's own working directory, relative to the scratchpad of the
/// session that launched it: `run-` and the run id's first eight
/// characters, the spelling every report already uses for a run.
pub(crate) fn working_dir(run_id: &str) -> String {
    format!("run-{}", run_id.chars().take(8).collect::<String>())
}

/// A PLACE FOR WORKING FILES (backlog dd747b4c, 2026-09-24). Every run
/// a session launches shares that session's scratchpad, and until this
/// line nothing named a place inside it, so each run wrote at the root
/// under whatever generic names came to mind. Page-audit runs 36f05857
/// and a3b88dbf, launched in parallel, both wrote `t1..t5` there, and
/// the /it run overwrote the receiving run's files between write and
/// filing: five backlog-items went in under the wrong audit, caught
/// only because the run re-read its titles. The path is relative
/// because the scratchpad's absolute path belongs to the harness, which
/// shows it to the agent and never to this verb.
pub(crate) fn working_dir_line(run_id: &str) -> String {
    format!(
        "Your working directory: {}/ inside your session's scratchpad directory — create it \
         before your first write. This is the {WORKING_DIR_REFERENCE} in your rules: every \
         working file (id lists, drafts, field files, commit message, probe, gate script, \
         logs) goes there, never at the scratchpad root, which every run the session \
         launches shares (backlog dd747b4c: two parallel runs wrote the same names there and \
         one filed five items carrying the other's content).",
        working_dir(run_id)
    )
}

/// Requested effort, with the Claude Code control named conditionally.
/// Printing this block is not an observed launch (2f7b8c00).
/// The effort as a CONTROL rather than a noun (backlog e720dd00,
/// 2026-09-19). Until this landed the block's `effort` was validated,
/// written onto the run packet and printed in the sentence above —
/// and nothing applied it, so every builder recorded `effort=high`
/// and ran at the session default. The harness takes reasoning effort
/// from an agent DEFINITION, so the declaration selects one: the hook
/// puts this name on the Agent call's `subagent_type`, and a prompt
/// pasted by hand names it here for the operator who pastes it.
pub(crate) fn effort_line(settings: &Settings) -> String {
    let name = subagent_type(settings);
    format!(
        "Requested effort: {}. For Claude Code, subagent_type {name} ({}/{name}.md) selects \
         the definition and the PreToolUse hook requests it on the Agent call. Other harnesses \
         must use their supported effort control. A printed brief is not launch evidence: \
         the native execution receipt records the actual harness and observed model, when known.",
        settings.effort,
        boss_jobs::agent_spec::DEFINITIONS_DIR
    )
}

/// The block's `budget_usd`, as the run is told it (car 3, backlog
/// cb78818d). It was rendered as a `--max-budget-usd` cap the agent
/// was to stop before; nothing in the tree passed that flag to a
/// session, and since backlog e6b2066f the number is a reading the
/// record compares a run against, the same one the claim door's
/// reservation reads.
pub(crate) fn budget_line(budget_usd: f64) -> String {
    // A SIGNAL, NOT A STOP (backlog e6b2066f). This line told every
    // builder to stop before its budget; once a run is priced from what
    // it consumed, about five times the old figure, that would have
    // stopped most of them mid-car, and David's direction (2026-09-23)
    // is that budgets must not limit building.
    format!(
        "Budget: ${budget_usd} is this run's declared budget, not a limit applied by this brief. \
         Spend is recorded only from verified native usage supplied by a supported adapter; \
         absent that evidence, usage and spend remain unknown. The configured model, effort, \
         budget, and context do not establish consumption. Do not stop work to stay under it."
    )
}

/// Where the brief comes from (design 511fa7d4 car 2b, backlog
/// da925366). `Rendered` is the hand-run verb: `boss brief`'s
/// rendering, printed to stdout. `Handed` is the hook's door
/// (`--from-hook`, `dispatch_hook.rs`): the prompt the Agent tool was
/// already given IS the brief — recorded verbatim, never printed, since
/// the operator wrote it and the agent already has it — and `session`
/// is the work-session packet the run belongs to, written as
/// `metadata.session` so the crew board can fold runs under their
/// crew.
#[derive(Debug, Clone, Copy)]
pub(crate) enum BriefSource<'a> {
    Rendered,
    Handed {
        prompt: &'a str,
        session: Option<&'a str>,
    },
}

/// The merging PATCH that makes the executing run a FACT on the step
/// it was claimed for (backlog dd6d44b7), under the same key
/// `boss gate` stamps on a gate-run — one spelling in this crate,
/// because it is the `link` the delivery rule follows
/// (`agent-run-delivers-when-its-step-is-done`, pinned below).
pub(crate) fn executing_run_patch(run_id: &str) -> Value {
    json!({ crate::gate::AGENT_RUN_KEY: run_id })
}

/// What a dispatch produced: the run's id and the exact prompt — the
/// brief plus the run section — whether it was printed (`Rendered`) or
/// handed back to the hook to put on the tool's input (`Handed`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Dispatched {
    pub run_id: String,
    pub prompt: String,
    /// The agent definition the declared effort selects, when this
    /// checkout HAS it (backlog e720dd00). `None` in a tree without
    /// the definitions — the hook then leaves the call's own type
    /// rather than naming a CPU that does not exist here.
    pub subagent_type: Option<String>,
    /// The isolation the profile's lane declares (backlog 65cea113);
    /// `None` when the lane would not read, and the hook then leaves
    /// the call's own.
    pub isolation: Option<Isolation>,
    /// Who the run's `building` step was placed with, when this dispatch
    /// placed it (backlog 2f7b8c00).
    pub building_assignee: Option<String>,
    /// The settings the run was filed with.
    pub settings: Settings,
    /// The launch planned for it, when one was asked for.
    pub plan: Option<Box<crate::dispatch_launch::Plan>>,
}

/// The cars that name this packet as the item they build — narrowed at
/// the server by the containment door (`metadata=`, url-encoded through
/// `job::QUERY_VALUE`, the one encoder every other caller uses).
///
/// Exact id, because that is what a car carries: all 189 `backlog_item`
/// values on the instance were full 36-char ids when this was measured
/// (2026-09-19). A car holding an 8-char PREFIX would not be found, and
/// that miss is today's behaviour — no refusal — never a wrong one.
pub(crate) fn cars_for_item_query(item_id: &str) -> String {
    let doc = json!({ boss_jobs::car::BACKLOG_ITEM: item_id }).to_string();
    format!(
        "/api/jobs?kind=ship-a-change&metadata={}&limit=50",
        percent_encoding::utf8_percent_encode(&doc, crate::job::QUERY_VALUE)
    )
}

/// THE LANDED-WORK REFUSAL (a7837d81). A packet whose fix is already on
/// main is refused BEFORE the claim, and the refusal names the car that
/// carried it.
///
/// WHAT WAS MEASURED, and why this is not a heuristic. On 2026-09-19
/// two packets were dispatched to builders at high effort after their
/// fixes had landed: d7fef617 (train #466, ~21 h earlier) and f47861a5
/// (train #471, ~19 h earlier). The first run was spent entirely
/// re-deriving a landed fix. The cause was NOT a missing link — of the
/// 188 merged cars on the instance, 175 named a closing `backlog_item`,
/// 6 named a `partial_item` and 7 named a `no_item_reason`, so every
/// one of them answered the question `require_item_answer` asks, and
/// not one of the 175 left its item open once the CAR closed. Both of
/// these cars named their packet correctly.
///
/// What they had in common is that they were still `open` at `Proven in
/// prod`: `ship-a-change` reaches `merged` off `steps.proven.done`, so
/// an unproven car never closes, `jobs.complete_linked_step` never
/// fires, and the item stays open for as long as the proof takes.
/// Twelve such cars were standing that morning, the oldest landed 58 h
/// earlier, holding ten open items between them — a population, not two
/// accidents, and the queue an automated runner drains.
///
/// So the question here is answered from the RECORD, never from the
/// tree: does a car naming this packet already satisfy
/// `boss_jobs::car::is_landed`? That is the same predicate `boss gate`
/// and the auto-park handler ask before filing a twin, and it is the
/// only "is this already fixed" question that can be answered without
/// reading code and guessing at it.
///
/// THE PROMPT IS THE DELIVERABLE, SO A DISCARDED ONE IS A REFUSAL
/// (backlog d268b260). `boss dispatch <packet> > prompt.txt` is what
/// you paste; the prompt prints ONCE, to stdout, after the step is
/// claimed and the run is filed. Send stdout to /dev/null and the claim
/// and the run survive while the only copy of the thing they exist to
/// produce does not.
///
/// Measured three times, every one by the session that keeps filing
/// about it: five runs orphaned on 2026-09-19 (`c8703bee`, gate-runs
/// carrying `agent_run: None`, all five recovered by hand), and twice
/// more on 2026-09-20 — the second while testing which packets were
/// already landed, an hour after writing the packet describing the
/// habit. Recovery is possible (the run id is on stderr) and costs a
/// re-render plus a hand substitution into the `BOSS_AGENT_RUN=<run id>`
/// placeholder, per run.
///
/// WHY THIS AND NOT "IS STDOUT A TTY". Piping the prompt into another
/// program is legitimate and a shell with no terminal is legitimate;
/// the only thing refused is output that is PROVABLY discarded. On
/// Linux `/proc/self/fd/1` resolves to `/dev/null` exactly then — a
/// file gets its path, a pipe `pipe:[…]`, a terminal `/dev/pts/N`.
/// Where /proc is absent (macOS, the workstation) the read fails, this
/// answers `None`, and nothing changes: a check that cannot see must
/// not refuse.
pub(crate) fn discarded_stdout_refusal() -> Option<String> {
    let target = std::fs::read_link("/proc/self/fd/1").ok()?;
    stdout_goes_nowhere(&target.to_string_lossy()).then(|| {
        "stdout is /dev/null, so this dispatch would CLAIM the step, FILE the run, and throw the \
         prompt away — the prompt is the deliverable, printed once and only here. Refused before \
         requesting a new claim.\n  \
         Save stdout to a prompt file or drop the redirect to read it. Five runs were orphaned \
         this way on 2026-09-19 and each needed the brief re-rendered \
         and its run id substituted by hand (c8703bee)."
            .to_string()
    })
}

/// Is this stdout provably discarded? Split out from the read so the
/// judgement is testable without a process whose fd 1 is /dev/null.
pub(crate) fn stdout_goes_nowhere(target: &str) -> bool {
    target == "/dev/null"
}

/// The `backlog-item` step that reads a delivery back from the live
/// system, and the `build` disposition that opens it. Pinned to the
/// protocol row by `the_read_back_step_is_the_protocols_own`.
const READ_BACK_KIND: &str = "backlog-item";
const READ_BACK_SLUG: &str = "prove-delivery";
const DELIVERED: &str = "delivered";

/// IS THIS STEP A DELIVERY READ BACK, which builds nothing (backlog
/// c84fffc5, 154092f7)? The landed-work and in-flight doors below stop a
/// second BUILD of one fix, and they judged every step of the packet:
/// 4e0feea0 and a74d06d3 stood at a ready `prove-delivery` with their car
/// merged and closed, and the dispatch of the one step that could close
/// them was refused as work already on main.
///
/// Answered from the RECORD, not the step's name: the packet's own build
/// completed as `delivered`, which is the protocol's predicate for that
/// step. Anything else is judged as before, the item's triage included.
pub(crate) fn is_delivery_read_back(job: &Value, step: &Value) -> bool {
    let slug = |s: &Value, is: &str| s.get("spec_slug").and_then(Value::as_str) == Some(is);
    job.get("kind").and_then(Value::as_str) == Some(READ_BACK_KIND)
        && slug(step, READ_BACK_SLUG)
        && crate::envelope::steps(job).into_iter().any(|s| {
            slug(s, boss_jobs::car::BUILD_SLUG)
                && s.get("status").and_then(Value::as_str) == Some("completed")
                && s.pointer("/metadata/disposition").and_then(Value::as_str) == Some(DELIVERED)
        })
}

/// The steps a packet stands at, as `slug` (title, status): what holds an
/// item open, for the refusal of one whose car has already closed.
fn stands_at(job: &Value) -> String {
    let now: Vec<String> = crate::envelope::steps(job)
        .into_iter()
        .map(crate::envelope::step_line)
        .filter(|s| s.now)
        .map(|s| format!("`{}` ({}, {})", s.slug, s.title, s.status))
        .collect();
    if now.is_empty() {
        "no ready or active step".to_string()
    } else {
        now.join(", ")
    }
}

/// The claim is re-read off each row rather than trusted from the
/// query: a server that ignored `metadata=` would answer the
/// unfiltered page, and an unnarrowed page must narrow nothing
/// (CLAUDE.md §Doors — a wrong target answers instead of erroring).
///
/// An OPEN landed car is named before a closed one: its unfinished proof
/// is what would close the item. With only closed cars the refusal says
/// so and names the step the item stands at (backlog c84fffc5): it used
/// to call every car "still open" and print `boss prove` and `boss car
/// unland`, and both refuse a closed car.
pub(crate) fn landed_answer_car<'a>(item_id: &str, cars: &'a [Value]) -> Option<&'a Value> {
    let mut landed = cars.iter().filter(|c| {
        c.pointer("/metadata/backlog_item").and_then(Value::as_str) == Some(item_id)
            && boss_jobs::car::is_landed(c)
    });
    let first = landed.next()?;
    if boss_jobs::car::is_open(first) {
        return Some(first);
    }
    landed.find(|c| boss_jobs::car::is_open(c)).or(Some(first))
}

pub(crate) fn landed_work_refusal(
    item_id: &str,
    cars: &[Value],
    stands_at: &str,
) -> Option<String> {
    let landed = landed_answer_car(item_id, cars)?;
    let branch = landed
        .pointer("/metadata/branch")
        .and_then(Value::as_str)
        .unwrap_or("?");
    let full = landed.get("id").and_then(Value::as_str).unwrap_or("?");
    let car = &full[..full.len().min(8)];
    let merge_ref = landed
        .pointer("/metadata/merge_ref")
        .and_then(Value::as_str)
        .filter(|r| !r.is_empty());
    let at = merge_ref.unwrap_or("main");
    // `boss car unland` REQUIRES --merge-ref (review 7fb6193c): the
    // repair is printed whole, filled from the car's own merge_ref, and
    // a car that recorded none names the placeholder rather than "main",
    // which is no merge sha.
    let unland_ref = merge_ref.unwrap_or("<merge sha>");
    let item = &item_id[..item_id.len().min(8)];
    let on_main = format!(
        "this packet's fix is ALREADY ON MAIN: car {car} ({branch}) merged at {at}.\n  \
         Dispatching it spends an agent run re-deriving landed work — measured twice on \
         2026-09-19 (a7837d81), 21 h and 19 h after the merge."
    );
    if !boss_jobs::car::is_open(landed) {
        let status = landed.get("status").and_then(Value::as_str).unwrap_or("?");
        let outcome = landed
            .pointer("/metadata/outcome")
            .and_then(Value::as_str)
            .unwrap_or("none recorded");
        return Some(format!(
            "{on_main}\n  \
             That car is {status} (outcome {outcome}), so it has no proof left to run and it is \
             not what holds this packet open: the packet stands at {stands_at}. Two repairs, in \
             order:\n    \
             boss step complete {item} --step <that step>\n      \
             if the car's work answers the packet, with the evidence the step's fields ask for\n    \
             boss dispatch {item} --force\n      \
             if the packet asks for MORE than that car carried, or main has since lost it, say \
             so and build the rest"
        ));
    }
    Some(format!(
        "{on_main}\n  \
         That car is still open because its proof has not completed, which is the only \
         reason its item did not close by itself. Three repairs, in order:\n    \
         boss prove {branch}\n      \
         runs the car's recorded probe; a pass closes the car AND this packet\n    \
         boss dispatch {item} --force\n      \
         if the packet asks for MORE than that car carried, say so and build the rest\n    \
         boss car unland {car} --merge-ref {unland_ref} --reverted-by <revert car|sha> \
         --superseded-by <car>\n      \
         if main has since REVERTED that car: this reads the merge, not the tree \
         (5314fb42), so a reverted car reads as landed until it is closed through \
         `unlanded`, after which this refusal stops"
    ))
}

/// THE IN-FLIGHT REFUSAL (5cb6530a). A packet an OPEN, unmerged car
/// already names is refused before the claim too, naming the car.
///
/// Measured 2026-09-23: open cars fc92b86a and 807d47bb named packets
/// 28dcc735 and 2d1d298e, and `boss dispatch` exited 0 on both, because
/// the landed-work door above reads only merged cars. Cars now exist
/// from build admission (689d1f7f): an unfinished build or a handed-back
/// gate is a repair target, while review and boarding still brake a
/// duplicate build (7b13c000). A car that
/// closed without merging (abandoned) carries nothing, and a landed one
/// is the landed door's, whose refusal names the proof to run.
///
/// This finds the car; [`in_flight_refusal_of`] words the refusal, which
/// the dispatch gives only when that car is not owed a repair
/// ([`read_repair`], backlog 99b7ae76).
fn in_flight_car<'a>(item_id: &str, cars: &'a [Value]) -> Option<&'a Value> {
    cars.iter()
        .find(|c| in_flight_under(boss_jobs::car::BACKLOG_ITEM, item_id, c))
}

/// Is `car` open, unmerged, and answering `item_id` through the edge
/// `key`? Re-read off the row: a server that ignored `metadata=` narrows
/// nothing.
fn in_flight_under(key: &str, item_id: &str, car: &Value) -> bool {
    car.pointer(&format!("/metadata/{key}"))
        .and_then(Value::as_str)
        == Some(item_id)
        && car.get("status").and_then(Value::as_str) == Some("open")
        && !boss_jobs::car::is_landed(car)
}

/// The open `partial_item` cars of an item — narrowed at the server on
/// the edge and on `status=open`, since a plan's landed pieces are
/// closed cars this read has no use for.
fn open_partial_cars_query(item_id: &str) -> String {
    format!(
        "{}&status=open",
        crate::prior_work::partial_cars_query(item_id)
    )
}

/// THE PARTIAL CAR'S REPAIR (backlog 390f9e55). A car built for ONE
/// PIECE of an item answers it as `partial_item`, and the in-flight door
/// read `backlog_item` alone, so a CHANGES verdict on a partial car had
/// no repair route: measured 2026-11-15 on car 5a1cbc09 (urgent item
/// 47601829), held at a6b3bd95 with review run 75a760c9's CHANGES, which
/// `boss dispatch 47601829` could not see and would have briefed as a
/// fresh build of the whole item.
///
/// A REPAIR TARGET, NEVER A REFUSAL. A partial car is by definition not
/// the whole fix (65a753b7), and an item may stand with many open ones —
/// 6bc062b1 had twelve that evening — so a partial car not owed a repair
/// does not stop the item's next piece: it is `None` here, and
/// `prior_work` still prints it in the brief. The first car owed a
/// repair is the answer; failing that, the first whose repair could not
/// be READ, because a failed read is not "not owed" (review 097cb662 B1)
/// and refuses unforced as a closing car's does.
///
/// ONLY A REVIEW'S OR THE DOCK'S RETURN (review 2170bf0a N1). An
/// UNFINISHED partial car reads as owed a `build` or `returned-gate`
/// repair. `build_packet` now lets `--started` retain partial provenance,
/// but that does not make every unfinished piece the item's next build.
/// This dispatch boundary remains conservative: only a review or dock
/// return selects the partial repair, while `prior_work` prints the other
/// open pieces. An UNREAD read is
/// still kept, whatever the car's stage: the read that failed is the one
/// that would have said the stage.
///
/// `Err` is the LISTING that could not be read in full, carried by
/// [`read_item_cars`] beside the closing cars rather than in place of
/// them (review 2170bf0a B1).
async fn partial_repair<F, Fut, G>(
    item_id: &str,
    fetch: &F,
    forge: &G,
) -> std::result::Result<Option<(Value, RepairRead)>, String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
    G: Fn(&str) -> Result<String>,
{
    let parts = open_partial_cars(item_id, fetch)
        .await
        .map_err(|e| format!("{e:#}"))?;
    let mut unread = None;
    for car in parts
        .iter()
        .filter(|c| in_flight_under(boss_jobs::car::PARTIAL_ITEM, item_id, c))
    {
        let id = car.get("id").and_then(Value::as_str).unwrap_or_default();
        match read_repair(id, fetch, forge).await {
            RepairRead::Owed(r)
                if matches!(
                    r.origin,
                    RepairOrigin::Review | RepairOrigin::DockRed | RepairOrigin::DockConflict
                ) =>
            {
                return Ok(Some((car.clone(), RepairRead::Owed(r))));
            }
            RepairRead::Unread(why) if unread.is_none() => {
                unread = Some((car.clone(), RepairRead::Unread(why)));
            }
            RepairRead::Owed(_) | RepairRead::Unread(_) | RepairRead::NotOwed(_) => {}
        }
    }
    Ok(unread)
}

/// EVERY open partial car of an item, page by page (review 2170bf0a B1):
/// `partial_cars_query` asks for one `limit=50` page, and an item past
/// fifty open pieces kept the rest — perhaps the car owed the repair — in
/// a tail this read refused rather than read. Strict where
/// `train::list_all_pages` is lenient: a page that comes back EMPTY short
/// of its total is an unread tail, never the end of the list, and a total
/// that moves between pages is a list that changed under the read.
async fn open_partial_cars<F, Fut>(item_id: &str, fetch: &F) -> Result<Vec<Value>>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
{
    let query = open_partial_cars_query(item_id);
    let mut cars: Vec<Value> = Vec::new();
    let mut expected = None;
    loop {
        let body = fetch(format!("{query}&offset={}", cars.len()))
            .await?
            .ok_or_else(|| anyhow::anyhow!("{query} answered no body"))?;
        let total = crate::train::list_total(&body)?;
        if expected.is_some_and(|was| was != total) {
            bail!("the open partial cars of {item_id} changed their total during the read");
        }
        expected = Some(total);
        let page = crate::train::rows(Some(body))?;
        if page.is_empty() && cars.len() < total {
            bail!(
                "the open partial cars of {item_id} answered {} of {total} rows: an unread tail",
                cars.len()
            );
        }
        cars.extend(page);
        if cars.len() >= total {
            return Ok(cars);
        }
    }
}

/// A refusal of the CAR DOORS — the landed-work door, the in-flight door
/// and the unread partial-car listing — typed, so a station pull can tell
/// "a car already carries this packet" from every other refusal (backlog
/// 96d3dd84). Measured 2026-11-27: `boss dispatch --next` was handed item
/// 78576624 at least five times between 13:17Z and 14:35Z, and each time
/// this door refused it ALREADY A CAR (car f2331744, held for review),
/// handed the claim back, and ended the pull, so the seat could pull
/// nothing at all. The pull now declines the packet and asks again
/// ([`native_pull_from`]); the doors' judgement is unchanged, and so is
/// what they say, word for word.
#[derive(Debug)]
pub(crate) struct CarriedByACar {
    pub(crate) packet: String,
    said: String,
}

impl CarriedByACar {
    fn new(packet: &str, said: String) -> Self {
        Self {
            packet: packet.to_string(),
            said,
        }
    }
}

impl std::fmt::Display for CarriedByACar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.said)
    }
}

impl std::error::Error for CarriedByACar {}

fn in_flight_refusal_of(item_id: &str, car: &Value) -> String {
    let branch = car
        .pointer("/metadata/branch")
        .and_then(Value::as_str)
        .unwrap_or("?");
    let full = car.get("id").and_then(Value::as_str).unwrap_or("?");
    let id = &full[..full.len().min(8)];
    let item = &item_id[..item_id.len().min(8)];
    format!(
        "this packet's fix is ALREADY A CAR: {id} ({branch}) is open and is not ready for \
         another build. Await its current gate, review or train; an unfinished car whose \
         building run has ended, a current CHANGES verdict, a dock re-gate garaged red, or a \
         dock replay that conflicts with main is admitted as a repair (7b13c000, f76b7661, \
         09530543).\n  \
         Dispatching an otherwise finished fix spends an agent run building it again (5cb6530a).\n    \
         boss dispatch {item} --force\n      \
         if the packet asks for MORE than that car carries, say so and build the rest"
    )
}

/// Why an existing car needs another build: a review sent it back, it
/// never reached a gate, its gate returned non-green (7b13c000), the
/// dock garaged its re-gate red (f76b7661), or the dock's replay of it
/// onto main conflicted (09530543).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RepairOrigin {
    Review,
    Build,
    ReturnedGate,
    DockRed,
    DockConflict,
}

impl RepairOrigin {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::Review => "review",
            Self::Build => "build",
            Self::ReturnedGate => "returned-gate",
            Self::DockRed => "dock-red",
            Self::DockConflict => "dock-conflict",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Repair {
    pub origin: RepairOrigin,
    pub car: String,
    pub branch: String,
    /// The reviewed head, or the last gated head (empty before a gate).
    pub head: String,
    /// The observed forge branch to continue, distinct from the judgement.
    pub continuation_head: Option<String>,
    /// The CHANGES run for Review; empty and omitted from the record otherwise.
    pub review: String,
    /// The red dock re-gate for DockRed; empty and omitted otherwise.
    pub gate_run: String,
    pub findings: String,
}

impl Repair {
    /// What the run packet records of it. The findings stay on the review
    /// run (or the gate-run), the one place they are written; the brief
    /// prints them.
    fn record(&self) -> Value {
        if self.origin == RepairOrigin::DockRed {
            return json!({"car": self.car, "branch": self.branch, "head": self.head,
                "origin": self.origin.as_str(), "gate_run": self.gate_run });
        }
        if self.origin != RepairOrigin::Review {
            return json!({"car": self.car, "branch": self.branch, "head": self.head,
                "origin": self.origin.as_str() });
        }
        let mut record = json!({ "car": self.car, "branch": self.branch, "head": self.head,
                "review": self.review });
        if let Some(head) = &self.continuation_head {
            record["continuation_head"] = json!(head);
        }
        record
    }
}

/// PURE: is `car` owed a repair on the strength of `run`'s review? The
/// in-flight door refused every open car alike, so a car whose
/// adversarial review returned `changes` — which cannot board until it is
/// repaired on its own branch — was answered "let that car land", and the
/// only road to the repair was `--force`, which also skips the duplicate
/// guard (measured 2026-10-16 on car ff1b7a35, review fae63341, backlog
/// 99b7ae76).
///
/// It reads the run the review step was DISPATCHED to — the newest, since
/// each dispatch writes the step's `agent_run` over the last — or an
/// earlier run opened on that step when it carries the newest verdict
/// ([`newest_verdict_run`], backlog 6ba6bb80), against its recorded review
/// binding first, else at `head`, the head the caller judged the unbound
/// car at ([`read_repair`]: its green's head, else the twice-read forge).
/// An operator STOP carries only observational
/// `hold_placed_at_head`, never a review binding (8bd1bcf5, A1916), so
/// repair admission cannot require `hold_sha`. A bound review needs no
/// forge read (review ef68a7b7 B3).
/// A release that already freed the car remains a refusal; a missing hold
/// alone does not erase a standing CHANGES verdict.
///
/// The two halves, composed: [`read_repair`] runs them apart, around its
/// one head reading, so this composite is the pure seam the tests drive.
#[cfg(test)]
pub(crate) fn repair_owed_at_head(car: &Value, run: &Value, head: &str) -> Result<Repair, String> {
    let recorded = changes_review(car, run)?;
    repair_at(car, run, recorded, head)
}

/// PURE: every fact a review repair of `car` stands on SHORT OF THE HEAD
/// — the car at the dock, its review not released, `run`'s review OF THIS
/// CAR, a CHANGES verdict, and a well-formed `reviewed_sha` — answering
/// the recorded review. Asked once, before any head is read, so a fault of
/// the verdict is named as one and never as the forge's (review d109ceeb
/// N2: the verdict was validated by judging it at its own `reviewed_sha`,
/// and a malformed one read "no readable current forge head").
fn changes_review<'a>(car: &Value, run: &'a Value) -> Result<&'a Value, String> {
    use boss_jobs::car_release as cr;
    fn s<'a>(v: &'a Value, p: &str) -> &'a str {
        v.pointer(p).and_then(Value::as_str).unwrap_or("").trim()
    }
    let car_id = s(car, "/id");
    let short = |id: &str| id[..id.len().min(8)].to_string();
    cr::holdable(car)?;
    // A RELEASED CAR IS OWED NOTHING (backlog 291a65bf). The release door
    // writes `hold: null` and a `release` record, and keeps `hold_sha`
    // and the step's `agent_run`, so every fact below can still hold on a
    // car it already freed — over a newer `changes` verdict when `boss
    // release --review` named an earlier reviewer. A repair pushed there
    // pulls a boardable car back to gated-then-changed.
    //
    // KEYED ON THE RELEASE RECORD, NOT ON A MISSING HOLD (review b67deef0
    // F1). A review hold cleared bare — a bare `boss release`, a raw
    // metadata PATCH — leaves the same `hold: null` beside `hold_sha` and
    // no release, and `mutating_verb::dock` holds that car again at the
    // same head; its `changes` verdict still stands, so its repair is
    // still owed. The dock reads the release record first, and so does
    // this. The hold is read by `stranded::marked`, the definition
    // the dock's holds and the release door's `JudgedHold` share.
    if let Some(release) = boss_jobs::car::released_review(car) {
        return Err(format!(
            "car {}'s review step carries no hold — the release at {} naming review run {} \
             lifted it (its hold_sha is kept), so the dock boards the car on that release and \
             no repair is owed",
            short(car_id),
            short(s(release, "/sha")),
            short(s(release, "/review"))
        ));
    }
    let recorded = review_of_this_car(car, run)?;
    let run_id = s(run, "/id");
    let verdict = s(recorded, "/verdict");
    if verdict != "changes" {
        return Err(format!(
            "review run {}'s verdict is {verdict:?}, not \"changes\"",
            short(run_id)
        ));
    }
    let reviewed = s(recorded, "/reviewed_sha");
    if !is_full_sha(reviewed) {
        return Err(format!(
            "review run {} records a malformed reviewed_sha ({reviewed:?}) — refused, not read \
             as a head",
            short(run_id)
        ));
    }
    Ok(recorded)
}

/// PURE: is `sha` a full 40-hex commit id?
fn is_full_sha(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

/// PURE: the repair `recorded` ([`changes_review`]) owes `car`, judged at
/// its review binding when it has one, else at `head`.
fn repair_at(car: &Value, run: &Value, recorded: &Value, head: &str) -> Result<Repair, String> {
    use boss_jobs::car_release as cr;
    fn s<'a>(v: &'a Value, p: &str) -> &'a str {
        v.pointer(p).and_then(Value::as_str).unwrap_or("").trim()
    }
    let car_id = s(car, "/id");
    let run_id = s(run, "/id");
    let short = |id: &str| id[..id.len().min(8)].to_string();
    let head = match boss_jobs::car::repair_head(car) {
        boss_jobs::car::RepairHead::Held(bound) => bound,
        boss_jobs::car::RepairHead::NeedsForge => head,
    };
    if !is_full_sha(head) {
        return Err(format!(
            "car {} has no readable current forge head",
            short(car_id)
        ));
    }
    let reviewed = s(recorded, "/reviewed_sha");
    if reviewed != head {
        // The owed act ends the refusal on a line of its own, so it can be
        // copied (backlog 22524c6e: three builder runs were admitted onto
        // car b16e373d, found the repair gated and built nothing). It names
        // the FULL car id: `boss dispatch` resolves a prefix only among the
        // newest 500 open and 5000 closed packets, and a car held for review
        // is old by construction, so a prefix answered "no job matches"
        // (review 2a262e27 B1). The short form is for reading (0a76509e).
        return Err(format!(
            "review run {} asked for changes at {}, and car {}'s judged head is {} — the \
             repair is in and owes a review of that head, not another build:\n    \
             boss dispatch {car_id} --step review",
            short(run_id),
            short(reviewed),
            short(car_id),
            short(head),
        ));
    }
    Ok(Repair {
        origin: RepairOrigin::Review,
        car: car_id.to_string(),
        branch: cr::branch_of(car)
            .map_err(|e| format!("{e:#}"))?
            .to_string(),
        head: head.to_string(),
        continuation_head: None,
        review: run_id.to_string(),
        gate_run: String::new(),
        findings: s(recorded, "/findings").to_string(),
    })
}

// Preserve main's pure held-head regression seam alongside this car's
// explicit observed-head seam. Admission still reads through read_repair.
#[cfg(test)]
fn repair_owed(car: &Value, run: &Value) -> Result<Repair, String> {
    let (head, _) = review_head(car).ok_or_else(|| "car records no review head".to_string())?;
    repair_owed_at_head(car, run, &head)
}

/// PURE: the review `run` recorded OF `car`, when `run` is the reviewer
/// `car`'s review step was last dispatched to, or an earlier run carrying
/// its newest verdict — the facts the repair door
/// ([`changes_review`]) and the decided-review door
/// ([`review_already_decided`]) both stand on, written once so the two
/// cannot drift (review b01eec95 N2; CLAUDE.md §9a): the run is the step's
/// newest `agent_run` or an earlier review of this car, an agent-run that
/// did not build the car, opened on
/// this car's review when it says where it was opened, and recording a
/// review whose `car` is this car. Each refusal names the fact that failed.
fn review_of_this_car<'a>(car: &Value, run: &'a Value) -> Result<&'a Value, String> {
    use boss_jobs::car_release as cr;
    fn s<'a>(v: &'a Value, p: &str) -> &'a str {
        v.pointer(p).and_then(Value::as_str).unwrap_or("").trim()
    }
    let car_id = s(car, "/id");
    let short = |id: &str| id[..id.len().min(8)].to_string();
    // A freed claim names its run as `released.from_run` (091ed832).
    let review = cr::reviewer_of_record(car).ok_or_else(|| {
        format!(
            "no reviewer has been dispatched to car {}'s review step yet",
            short(car_id)
        )
    })?;
    let run_id = s(run, "/id");
    // An EARLIER review run is judged when it carries the newest verdict
    // (backlog 6ba6bb80) — then it must say it was opened on this car;
    // the check below holds it to the review step.
    if run_id != review && s(run, "/metadata/packet") != car_id {
        return Err(format!(
            "the run read is {}, which was not opened on car {}'s review, and its review step \
             names {}",
            short(run_id),
            short(car_id),
            short(review)
        ));
    }
    if s(run, "/kind") != "agent-run" {
        return Err(format!("{} is not an agent-run", short(run_id)));
    }
    if cr::builder_run(car) == Some(run_id) {
        return Err(format!(
            "run {} built car {} — the builder's review is no review",
            short(run_id),
            short(car_id)
        ));
    }
    let opened_on = s(run, "/metadata/packet");
    if !opened_on.is_empty()
        && (opened_on != car_id || s(run, "/metadata/step") != boss_jobs::car::REVIEW_SLUG)
    {
        return Err(format!(
            "run {} was opened on {} `{}`, not on car {}'s review",
            short(run_id),
            short(opened_on),
            s(run, "/metadata/step"),
            short(car_id)
        ));
    }
    let key = format!("/metadata/{}", cr::REVIEW_KEY);
    let recorded = run.pointer(&key).ok_or_else(|| {
        format!(
            "review run {} records no verdict yet (boss review)",
            short(run_id)
        )
    })?;
    // PRESENT BUT NOT AN OBJECT is refused as malformed, never read as
    // "no verdict" (review 3335b3aa B1): `newest_verdict_run` judges such
    // a run in place of an older verdict, so this is where it must stop.
    if !recorded.is_object() {
        return Err(format!(
            "review run {} records a malformed review record ({recorded}) — refused, not read \
             as a verdict",
            short(run_id)
        ));
    }
    if s(recorded, "/car") != car_id {
        return Err(format!(
            "run {}'s review is of car {}, not {}",
            short(run_id),
            short(s(recorded, "/car")),
            short(car_id)
        ));
    }
    Ok(recorded)
}

/// Every agent run opened on `car_id`'s review step — the step's
/// `agent_run` names only the newest (backlog 6ba6bb80).
pub(crate) fn review_runs_query(car_id: &str) -> String {
    let doc = json!({ "packet": car_id, "step": boss_jobs::car::REVIEW_SLUG }).to_string();
    format!(
        "/api/jobs?kind=agent-run&metadata={}&limit=200",
        percent_encoding::utf8_percent_encode(&doc, crate::job::QUERY_VALUE)
    )
}

/// PURE: the review run a repair is judged on — the newest by
/// `opened_at` of the runs opened on `car_id`'s review step that CARRY
/// a verdict (backlog 6ba6bb80). Measured 2026-10-21: seven held cars
/// had a newer review run that closed `refused` with no verdict, and
/// reading only the newest run let that refusal mask the standing
/// `changes` at the same head. A run with no review key is skipped
/// however new it is; `None` when no run carries one. A run whose key
/// is PRESENT counts whatever its shape, so a malformed record is the
/// one judged — and refused by [`changes_review`] — rather than skipped
/// for an older verdict (review 3335b3aa B1: skipping it failed open
/// where main refused). Ordered by the run's `opened_at`, not the
/// record's own `at`: the step is claimed by one run at a time, so
/// overlapping runs are rare (review 3335b3aa N1).
pub(crate) fn newest_verdict_run<'a>(car_id: &str, runs: &'a [Value]) -> Option<&'a Value> {
    let at = |r: &Value| {
        r.get("opened_at")
            .and_then(Value::as_str)
            .and_then(|t| t.parse::<chrono::DateTime<chrono::Utc>>().ok())
    };
    runs.iter()
        .filter(|r| {
            r.pointer("/metadata/packet").and_then(Value::as_str) == Some(car_id)
                && r.pointer("/metadata/step").and_then(Value::as_str)
                    == Some(boss_jobs::car::REVIEW_SLUG)
                && r.pointer(&format!("/metadata/{}", boss_jobs::car_release::REVIEW_KEY))
                    .is_some()
        })
        .max_by_key(|r| at(r))
}

/// What the repair read ([`read_repair`]) learned of the open car naming
/// a packet. THREE outcomes, not two (review 097cb662 B1): a read that
/// failed and a judgement that no repair is owed were one `Err(String)`
/// until 2026-10-20, so the callers that are quiet on "not owed" — a
/// forced dispatch, a hand-run brief — were just as quiet when nothing
/// had been judged at all, and a builder repaired blind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RepairRead {
    /// A CHANGES verdict at the head the decided-review door reads (the
    /// review binding, else the car's green) or, failing that, at the
    /// independently read current forge head; an unfinished build, a
    /// returned gate, or a garaged dock re-gate.
    Owed(Repair),
    /// The car and its reviewer were read, and no repair is owed: the
    /// fact that failed ([`changes_review`], [`repair_at`]).
    NotOwed(String),
    /// A read the judgement needs failed, naming that read: nothing was
    /// judged, so nothing is known about a repair.
    Unread(String),
}

/// Read the car in full (a list row carries no step metadata) and the
/// newest verdict-bearing run when it has reached review, then judge
/// them ([`changes_review`], then [`repair_at`] at one head). Unfinished
/// cars need no invented review.
/// Every review-path "not owed" goes on to the dock's own record
/// ([`dock_return_or`]: a garaged red, then a replay conflict). Failed
/// or incomplete reads are Unread; only the completed judgement can
/// establish NotOwed (review024e1227).
async fn read_repair<F, Fut, G>(car_id: &str, fetch: F, forge: G) -> RepairRead
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
    G: Fn(&str) -> Result<String>,
{
    let read = |path: String| {
        let fut = fetch(path.clone());
        async move {
            fut.await
                .map_err(|e| format!("{path} could not be read ({e:#})"))?
                .ok_or_else(|| format!("{path} answered no body"))
        }
    };
    let car = match read(format!("/api/jobs/{car_id}")).await {
        Ok(car) => car,
        Err(why) => return RepairRead::Unread(why),
    };
    if let Some(repair) = unfinished_repair(&car) {
        // An unfinished car can still belong to a live builder (including
        // after a lost gate). The gate step names any later adopting run;
        // the car's agent_run is only its original builder (review 88b293e8).
        let owner = crate::train::find_step(&car, boss_jobs::car::GATE_SLUG, boss_jobs::car::GATE)
            .and_then(|gate| gate.pointer("/metadata/build_run"))
            .or_else(|| car.pointer("/metadata/agent_run"));
        let Some(owner) = owner
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return RepairRead::Unread(format!("car {car_id} names no readable building run"));
        };
        let run = match read(format!("/api/jobs/{owner}")).await {
            Ok(run) => run,
            Err(why) => return RepairRead::Unread(why),
        };
        if run.get("id").and_then(Value::as_str) != Some(owner)
            || run.get("kind").and_then(Value::as_str) != Some("agent-run")
        {
            return RepairRead::Unread(format!(
                "/api/jobs/{owner} did not identify its building agent-run"
            ));
        }
        return match run.get("status").and_then(Value::as_str) {
            Some("closed") => RepairRead::Owed(repair),
            Some("open") => RepairRead::NotOwed(format!(
                "car {car_id}'s building run {owner} is still open — await that run's end"
            )),
            _ => RepairRead::Unread(format!(
                "/api/jobs/{owner} names no readable building-run status"
            )),
        };
    }
    let review = boss_jobs::car_release::reviewer_of_record(&car)
        .unwrap_or_default()
        .to_string();
    let run = if review.is_empty() {
        Value::Null
    } else {
        let query = review_runs_query(car_id);
        let listing = match read(query.clone()).await {
            Ok(listing) => listing,
            Err(why) => return RepairRead::Unread(why),
        };
        let Some(runs) = listing.get("data").and_then(Value::as_array) else {
            return RepairRead::Unread(format!("{query} answered no rows"));
        };
        let total = listing.get("total").and_then(Value::as_u64);
        if total != Some(runs.len() as u64) {
            return RepairRead::Unread(format!(
                "{query} answered {} rows of {} — the newest verdict cannot be judged from part \
                 of the review runs",
                runs.len(),
                total.map_or("no total".to_string(), |t| t.to_string())
            ));
        }
        let judged = newest_verdict_run(car_id, runs)
            .and_then(|r| r.get("id"))
            .and_then(Value::as_str)
            .unwrap_or(&review);
        match read(format!("/api/jobs/{judged}")).await {
            Ok(run) => run,
            Err(why) => return RepairRead::Unread(why),
        }
    };
    // Validate reviewer identity, newest verdict, CHANGES, release state and
    // the verdict's own head before reading any head. An irrelevant or
    // unread car grants nothing. A review that owes no repair (a released
    // car above all) still goes on to the dock's own record, as on main
    // (f76b7661): a release frees a car from its review, never from a red
    // its dock re-gate garaged.
    let recorded = match changes_review(&car, &run) {
        Ok(recorded) => recorded,
        Err(why) => return dock_return_or(&car, why, &forge),
    };
    let reviewed = recorded
        .get("reviewed_sha")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    // ONE HEAD READING FOR BOTH DOORS (review d109ceeb N-B1): first the
    // head the decided-review door reads ([`review_head`]) — the review
    // binding, else the head the car's green vouches for. A bound car is
    // judged there alone (review ef68a7b7 B3); an unbound one is judged
    // there when its verdict names it, as main's
    // 6b7ce015 admitted it. Judged at the forge alone, a repair attempt
    // published at H2 and red left the car's green at H1: this door said
    // "owes a review of H2" while the decided-review door said "decided at
    // H1, dispatch the repair", and only `--force` passed either. So the
    // two doors refuse on complementary facts: whenever this door names
    // the review, `reviewed_sha` is not the head that door reads. An owed
    // repair then observes its separate continuation at the forge (P1).
    let bound = matches!(
        boss_jobs::car::repair_head(&car),
        boss_jobs::car::RepairHead::Held(_)
    );
    if let Some((judged, _)) = review_head(&car)
        && (bound || judged == reviewed)
    {
        return match repair_at(&car, &run, recorded, &judged) {
            Ok(mut repair) => match continuation_head(&repair.branch, &forge) {
                Ok(head) => {
                    repair.continuation_head = Some(head);
                    RepairRead::Owed(repair)
                }
                Err(why) => RepairRead::Unread(why),
            },
            Err(why) => dock_return_or(&car, why, &forge),
        };
    }
    // The forge, read twice, for a car whose green names another head or
    // none at all — the ungated cars (an unheld park the review read at
    // the forge, the 8bd1bcf5 sequence) main's reading could not serve.
    let branch = match boss_jobs::car_release::branch_of(&car) {
        Ok(branch) => branch,
        Err(why) => return dock_return_or(&car, format!("{why:#}"), &forge),
    };
    let head = match continuation_head(branch, &forge) {
        Ok(head) => head,
        Err(why) => return RepairRead::Unread(why),
    };
    match repair_at(&car, &run, recorded, &head) {
        Ok(mut repair) => {
            repair.continuation_head = Some(head);
            RepairRead::Owed(repair)
        }
        Err(not) => dock_return_or(&car, not, &forge),
    }
}

/// A judgement anchor is not a checkout identity (review a82dc281 P1).
/// Observe the continuation independently and refuse a moving or unread ref.
pub(crate) fn continuation_head<G>(branch: &str, forge: G) -> Result<String, String>
where
    G: Fn(&str) -> Result<String>,
{
    let reference = format!("refs/heads/{branch}");
    let head =
        forge(&reference).map_err(|why| format!("continuation head for {reference}: {why:#}"))?;
    if !is_full_sha(&head) {
        return Err(format!("continuation head for {reference} is malformed"));
    }
    match forge(&reference) {
        Ok(again) if again == head => Ok(head),
        Ok(_) => Err(format!(
            "continuation head for {reference} moved during admission"
        )),
        Err(why) => Err(format!(
            "rechecking continuation head for {reference}: {why:#}"
        )),
    }
}

/// PURE: the review path found no repair (`not`) — is one owed on the
/// dock's own record instead? (backlog f76b7661.) Measured 2026-11-11: car
/// 4b740c44 was released on review e55ae009, then its dock re-gate went
/// red twice at head cd42d891 and the dock GARAGED it, its sentence
/// telling the car's builder to repair it (`dock_red::RegateRed::reason`)
/// — while this door refused that builder because the release had freed
/// the car, offering only `--force`. A release frees a car from its
/// REVIEW; a garaged red is a later fact the dock reads ahead of it, and
/// it owes a build. Read AFTER the review path, so a standing CHANGES
/// verdict still briefs its findings.
///
/// Owed only when the red is garaged — the dock has stopped retrying it,
/// while a single red may be main's and the dock re-gates it on the next
/// main move — and judged the head the dock's stamp now stands at: a
/// stamp that moved on to another head has a re-gate of it in flight, and
/// that verdict is the one to await. Otherwise `not` stands, with the
/// red's own sentence beside it when one stands.
fn dock_red_or(car: &Value, not: String) -> RepairRead {
    let Some(md) = car.get("metadata") else {
        return RepairRead::NotOwed(not);
    };
    let Some(red) = boss_jobs::dock_red::regate_red(md) else {
        return RepairRead::NotOwed(not);
    };
    let stamped = md
        .get(boss_jobs::dock_red::BASE_REGATE)
        .and_then(|s| s.get("head"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    // Each sentence added to `not` starts a line of its own: `not` may
    // end on a command to copy (repair_owed's owed review, 22524c6e).
    if stamped != red.head {
        return RepairRead::NotOwed(format!(
            "{not}\n  its dock re-gate {} went red at head {}, and the dock has since replayed \
             it at {} — await that re-gate",
            &red.gate_run[..red.gate_run.len().min(8)],
            &red.head[..red.head.len().min(8)],
            &stamped[..stamped.len().min(8)]
        ));
    }
    if !red.garaged {
        return RepairRead::NotOwed(format!("{not}\n  {}", red.reason()));
    }
    let (Some(id), Some(branch)) = (
        car.get("id").and_then(Value::as_str),
        car.pointer("/metadata/branch").and_then(Value::as_str),
    ) else {
        return RepairRead::NotOwed(not);
    };
    let checks = if red.checks.is_empty() {
        "no check named".to_string()
    } else {
        red.checks.join(", ")
    };
    RepairRead::Owed(Repair {
        origin: RepairOrigin::DockRed,
        car: id.to_string(),
        branch: branch.to_string(),
        findings: format!(
            "The dock replayed this car at head {} onto main {} and re-gated it; gate-run {} \
             went {} on {checks}. {}",
            red.head,
            red.main,
            red.gate_run,
            red.verdict,
            red.reason()
        ),
        head: red.head,
        continuation_head: None,
        review: String::new(),
        gate_run: red.gate_run,
    })
}

/// The dock's own record, read after the review path found no repair
/// (`not`): a garaged red ([`dock_red_or`]), else a replay conflict
/// ([`dock_conflict_or`]).
fn dock_return_or<G>(car: &Value, not: String, forge: G) -> RepairRead
where
    G: Fn(&str) -> Result<String>,
{
    match dock_red_or(car, not) {
        RepairRead::NotOwed(not) => dock_conflict_or(car, not, forge),
        read => read,
    }
}

/// Is a repair owed on the dock's record of a replay that CONFLICTED with
/// main (backlog 09530543, finish line 2)? Measured 2026-11-20: car
/// de92ef9b conflicted with main on StationPage.svelte, and this door
/// answered "ALREADY A CAR ... not ready for another build" until a
/// re-gate the replay could never produce had garaged it; only `--force`
/// passed, which also skips the duplicate guard. A conflict cannot be
/// re-gated away: the dock replays the car onto each main that moves and
/// is refused each time, so it is owed a build on its own branch now.
///
/// The dock's walk writes the conflict onto the car's stamp
/// (`RegateStamp::with_refused_replay`, the main and head git could not
/// merge), and it is owed only while BOTH forge refs still stand there
/// and the car's receipt vouches for that head
/// (`dock_regate::current_replay_conflict`, the qualifier orient reads):
/// a branch or main that moved since is the dock's to replay again. Each
/// ref is read twice ([`continuation_head`]), and a ref that cannot be
/// read is Unread, never "not owed". A car carrying no conflict costs no
/// read. The stamp is read as the garaged red is, off the car, without
/// the audit attribution orient adds: that walk reads twelve events, and
/// review 2da10700 measured a live conflict leaving that window in about
/// an hour, so requiring it would refuse exactly the long-standing
/// conflicts this exists for.
fn dock_conflict_or<G>(car: &Value, not: String, forge: G) -> RepairRead
where
    G: Fn(&str) -> Result<String>,
{
    use crate::train::dock_regate::{RegateStamp, current_replay_conflict};
    let Some(stamp) = RegateStamp::of(car).filter(|s| s.conflict.is_some()) else {
        return RepairRead::NotOwed(not);
    };
    let (Some(id), Some(branch)) = (
        car.get("id").and_then(Value::as_str),
        car.pointer("/metadata/branch").and_then(Value::as_str),
    ) else {
        return RepairRead::NotOwed(not);
    };
    let main = match continuation_head("main", &forge) {
        Ok(main) => main,
        Err(why) => return RepairRead::Unread(why),
    };
    let head = match continuation_head(branch, &forge) {
        Ok(head) => head,
        Err(why) => return RepairRead::Unread(why),
    };
    let refs = std::collections::BTreeMap::from([("main", main.as_str()), (branch, head.as_str())]);
    let Some(conflict) = current_replay_conflict(car, &refs) else {
        let (was_main, was_head) = stamp.conflict.map(|c| (c.main, c.head)).unwrap_or_default();
        // Its own line: `not` may end on a command to copy (22524c6e).
        return RepairRead::NotOwed(format!(
            "{not}\n  its dock replay of head {} onto main {} conflicted, and that is no longer \
             current (the forge holds main {} and the branch at {}) — the dock replays it again \
             on its next pass",
            &was_head[..was_head.len().min(8)],
            &was_main[..was_main.len().min(8)],
            &main[..8],
            &head[..8]
        ));
    };
    RepairRead::Owed(Repair {
        origin: RepairOrigin::DockConflict,
        car: id.to_string(),
        branch: branch.to_string(),
        findings: format!(
            "The dock replayed this car at head {} onto main {}, and git stopped on a conflict: \
             {}",
            conflict.head, conflict.main, stamp.refused
        ),
        head: conflict.head,
        continuation_head: Some(head),
        review: String::new(),
        gate_run: String::new(),
    })
}

/// Cars exist at build now (7b13c000), before any review. Use the
/// same building-car judgement as adoption, then distinguish an
/// unbound build from a gate actually handed back. An active gate or
/// a partial/stale hand-back is not permission to start another run.
/// This is only a candidate: read_repair must also observe its builder closed.
pub(crate) fn unfinished_repair(car: &Value) -> Option<Repair> {
    if !boss_jobs::car::is_building(car) {
        return None;
    }
    let gate = crate::train::find_step(car, boss_jobs::car::GATE_SLUG, boss_jobs::car::GATE)?;
    let status = gate.get("status")?.as_str()?;
    let bound = gate.pointer("/metadata/gate_run").filter(|v| !v.is_null());
    let origin = if matches!(status, "pending" | "ready") && bound.is_none() {
        RepairOrigin::Build
    } else if status == "ready" {
        let run = bound?.as_str().filter(|s| !s.trim().is_empty())?;
        let last = gate.pointer("/metadata/last_verdict")?;
        if last.get("gate_run").and_then(Value::as_str) != Some(run)
            || !matches!(
                last.get("verdict").and_then(Value::as_str),
                Some("failed" | "lost" | "refused" | "withdrawn")
            )
        {
            return None;
        }
        RepairOrigin::ReturnedGate
    } else {
        return None;
    };
    Some(Repair {
        origin,
        car: car.get("id")?.as_str()?.to_string(),
        branch: car.pointer("/metadata/branch")?.as_str()?.to_string(),
        head: gate
            .pointer("/metadata/gated_head")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        review: String::new(),
        gate_run: String::new(),
        findings: "Continue the unfinished build or repair the returned gate on this car's branch; its previous building run has ended."
            .into(),
        continuation_head: None,
    })
}

/// The line a caller that admits an unjudged car SAYS (review 097cb662
/// B1): the car, the read that failed, and what the brief therefore
/// lacks. Both `boss dispatch --force` and `boss brief` print it.
pub(crate) fn unread_repair_line(car: &Value, why: &str) -> String {
    let id = car.get("id").and_then(Value::as_str).unwrap_or("?");
    format!(
        "car {} names this packet, and whether it is owed a repair was NOT judged: {why} — \
         so this brief carries no REPAIR section (f2b4385a)",
        &id[..id.len().min(8)]
    )
}

/// What the cars naming a packet say about it: the list as the server
/// serves it, and the open, unmerged car among them with what its
/// repair read learned ([`read_repair`]).
pub(crate) struct ItemCars {
    pub cars: Vec<Value>,
    pub in_flight: Option<(Value, RepairRead)>,
    /// The item's open partial cars could not be read in full — the read
    /// that failed (review 2170bf0a B1). Beside `cars`, never in place of
    /// them: the closing cars WERE read, so the landed door still judges.
    /// Set only when no closing car is in flight, since only then are the
    /// partial cars read.
    pub unread_partials: Option<String>,
}

/// The line a caller SAYS, or the dispatch refuses with, when the open
/// partial cars could not be read in full (review 2170bf0a B1): one of
/// them may be owed a repair, and nothing judged whether it is.
pub(crate) fn unread_partials_line(item_id: &str, why: &str) -> String {
    format!(
        "the open partial cars of {} were NOT read in full: {why} — whether one is owed a \
         repair was not judged, so this brief carries no REPAIR section (390f9e55)",
        &item_id[..item_id.len().min(8)]
    )
}

/// THE IN-FLIGHT DOOR'S VERDICT on the open car naming `item_id`: the
/// repair the run is briefed with, and the line said on stderr — or, as
/// `Err`, the refusal. Unforced, a car not owed a repair and a car whose
/// repair could not be read are both refused (99b7ae76). Forced, both
/// are admitted with no repair; only the UNREAD one is said, because
/// nothing was judged there, while "not owed" stays quiet (f2b4385a's
/// excludes; review 097cb662 B1).
pub(crate) fn in_flight_door(
    item_id: &str,
    in_flight: Option<(Value, RepairRead)>,
    force: bool,
) -> std::result::Result<(Option<Repair>, Option<String>), String> {
    match in_flight {
        None => Ok((None, None)),
        Some((_, RepairRead::Owed(r))) => {
            if r.origin == RepairOrigin::DockRed {
                let said = format!(
                    "boss dispatch: car {} ({}) is garaged at the dock: its re-gate {} went red \
                     at head {} — dispatched as that car's REPAIR on its own branch, not a \
                     second build (f76b7661)",
                    &r.car[..r.car.len().min(8)],
                    r.branch,
                    &r.gate_run[..r.gate_run.len().min(8)],
                    &r.head[..r.head.len().min(12)]
                );
                return Ok((Some(r), Some(said)));
            }
            if r.origin == RepairOrigin::DockConflict {
                let said = format!(
                    "boss dispatch: car {} ({}) cannot ride: the dock's replay of its head {} \
                     onto main hit a conflict, and both forge refs still stand there — \
                     dispatched as that car's REPAIR on its own branch, not a second build \
                     (09530543)",
                    &r.car[..r.car.len().min(8)],
                    r.branch,
                    &r.head[..r.head.len().min(12)]
                );
                return Ok((Some(r), Some(said)));
            }
            if r.origin != RepairOrigin::Review {
                let said = format!(
                    "boss dispatch: unfinished car {} ({}) is this run's repair target; adopt its branch, not a second car (7b13c000)",
                    r.car, r.branch
                );
                return Ok((Some(r), Some(said)));
            }
            let said = format!(
                "boss dispatch: car {} ({}) is held, and review run {} asked for changes at its \
                 head {} — dispatched as that car's REPAIR on its own branch, not a second \
                 build (99b7ae76)",
                &r.car[..r.car.len().min(8)],
                r.branch,
                &r.review[..r.review.len().min(8)],
                &r.head[..r.head.len().min(12)]
            );
            Ok((Some(r), Some(said)))
        }
        Some((car, RepairRead::NotOwed(not) | RepairRead::Unread(not))) if !force => Err(format!(
            // `not` may end on a command to copy, so this sentence takes
            // its own line rather than trailing it (review 13ae3d1d N4).
            "{}\n  not a repair: {not}\n  A car whose review asked for changes at the head it \
             stands at is dispatched as its repair without --force (99b7ae76).",
            in_flight_refusal_of(item_id, &car)
        )),
        Some((_, RepairRead::NotOwed(_))) => Ok((None, None)),
        Some((car, RepairRead::Unread(why))) => Ok((
            None,
            Some(format!(
                "boss dispatch --force: {}",
                unread_repair_line(&car, &why)
            )),
        )),
    }
}

/// THE ONE REPAIR READ (backlog f2b4385a). Both `boss dispatch` and
/// `boss brief` call it, so a car a review sent back with changes is
/// named in every brief its packet gets. Until then the read sat inside
/// the dispatch's `if !force`, and `boss brief` passed no repair at all:
/// a forced or hand-briefed builder was told nothing of the car, its head
/// or the findings, and session B wrote them into a prompt by hand on
/// 2026-10-20 (399ee6c3). The verdict is the CALLER's: the dispatch
/// refuses a car not owed a repair unless forced; the brief names none.
pub(crate) async fn read_item_cars<F, Fut, G>(item_id: &str, fetch: F, forge: G) -> Result<ItemCars>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
    G: Fn(&str) -> Result<String>,
{
    let cars = fetch(cars_for_item_query(item_id))
        .await
        .and_then(crate::train::rows)?;
    // The closing car first, as before; only an item with none in flight
    // reads its partial cars (backlog 390f9e55). A partial listing that
    // fails is CARRIED, never `?`-ed: that turned this whole read into
    // `Err`, which the dispatch reads as "nothing judged", and the closing
    // cars it had already read — a landed one among them — went unjudged
    // (review 2170bf0a B1).
    let (in_flight, unread_partials) = match in_flight_car(item_id, &cars) {
        Some(car) => {
            let car_id = car.get("id").and_then(Value::as_str).unwrap_or_default();
            (
                Some((car.clone(), read_repair(car_id, &fetch, &forge).await)),
                None,
            )
        }
        None => match partial_repair(item_id, &fetch, &forge).await {
            Ok(found) => (found, None),
            Err(why) => (None, Some(why)),
        },
    };
    Ok(ItemCars {
        cars,
        in_flight,
        unread_partials,
    })
}

/// How every repair takes its car's branch: under a local name of its
/// own that TRACKS the forge branch (backlog 47f42c1a, 49a64236,
/// 69af68dd). The car's own name is usually still checked out in an
/// earlier builder's worktree, so `checkout -b <branch> origin/<branch>`
/// failed on five repair runs in one day; `--started` keys the car on
/// the branch a local branch tracks (`worktree_tracked_car_branch`,
/// d5bebca7), so the local name costs nothing.
fn repair_adopts(car8: &str, branch: &str) -> String {
    format!(
        "fetch, then adopt the car's branch under a local name of its own that tracks \
         the forge branch, `git -C <your worktree> checkout -b repair/{car8}-<run8> --track \
         origin/{branch}`, where <run8> is the first 8 characters of your run id — never \
         under the car's own name, which an earlier builder's worktree usually still holds"
    )
}

/// What a repair does once its tracking branch is checked out: only then
/// the receipt, which taken earlier binds the worker to origin/main that
/// the car never descends from (e35404e4, 748f02bc); every push to the
/// car branch as a fast-forward; and no rewrite of a commit the worker
/// already took (97a85957).
fn repair_receipt_and_push(branch: &str) -> String {
    format!(
        "Run THE RUN's worker receipt (`boss dispatch <run> --started`) only AFTER that \
         checkout, so the worker binds at the car's head and adopts this car. Push every \
         commit to the car's branch as a fast-forward, `git -C <your worktree> push origin \
         HEAD:{branch}`, and never amend, reset or squash a commit after the receipt \
         (builder rule 5)"
    )
}

/// The brief's section for a repair run, placed under the packet.
pub(crate) fn repair_section(r: &Repair) -> String {
    let car8 = &r.car[..r.car.len().min(8)];
    let adopt = repair_adopts(car8, &r.branch);
    let receipt = repair_receipt_and_push(&r.branch);
    if r.origin == RepairOrigin::DockRed {
        let car = car8;
        return format!(
            "== REPAIR — this packet's car is garaged at the dock: its re-gate went red; repair \
             it on its own branch ==\n\n\
             car:       {}\n\
             branch:    {}\n\
             head:      {}   (the dock's replay of the car onto main, the head the red judged)\n\
             gate-run:  {}\n\
             origin:    {}\n\n\
             What the dock recorded:\n\n{}\n\n\
             This run REPAIRS car {car}; it does not build the fix again (backlog f76b7661). \
             So rule 1's branch-from-origin/main does not apply: {adopt}; and confirm its head \
             is the head above. If it is not, the branch moved after the red: build nothing \
             and report what you found. {receipt}. Read the gate-run's receipt for the \
             failing check before you change anything — if main's own gate is red on the same \
             check, the red is main's, not this car's: build nothing and report it. Otherwise \
             commit the repair on top, push it, and re-gate with `boss gate \
             --rebase --park-*` (and the `--hold` the TRUST BOUNDARY section prints when there \
             is one), so the green refreshes this car in place and clears its red.\n",
            r.car,
            r.branch,
            r.head,
            r.gate_run,
            r.origin.as_str(),
            r.findings,
        );
    }
    if r.origin == RepairOrigin::DockConflict {
        let car = car8;
        return format!(
            "== REPAIR — this packet's car cannot ride: the dock's replay of it onto main hit a \
             conflict; repair it on its own branch ==\n\n\
             car:       {}\n\
             branch:    {}\n\
             head:      {}   (the car's head, which git could not replay onto main)\n\
             origin:    {}\n\n\
             What the dock recorded:\n\n{}\n\n\
             This run REPAIRS car {car}; it does not build the fix again (backlog 09530543). \
             So rule 1's branch-from-origin/main does not apply: {adopt}; and confirm its head \
             is the head above. If it is not, the branch moved after the replay: build nothing \
             and report what you found. {receipt}. Then `git -C <your worktree> fetch origin` \
             and `git -C <your worktree> merge origin/main` (a normal merge commit; trains \
             squash), resolve the conflict keeping both sides' intent, run targeted checks and \
             the pre-flight, push, and re-gate with `boss gate --rebase --park-*` (and the \
             `--hold` the TRUST BOUNDARY section prints when there is one), so the green \
             refreshes this car in place.\n",
            r.car,
            r.branch,
            r.head,
            r.origin.as_str(),
            r.findings,
        );
    }
    if r.origin != RepairOrigin::Review {
        return format!(
            "== REPAIR — continue this unfinished car whose building run has ended ==\n\ncar: {}\nbranch: {}\nlast gated head (empty before a gate): {}\norigin: {}\n\nContinue the forge branch in your own worktree, rather than branch from origin/main or file another car: {adopt}. The last gated head is historical, not a review hold. {receipt}. --started adopts this same car; gate with its park flags so the green refreshes it in place. No reviewer verdict is claimed by this dispatch.\n",
            r.car,
            r.branch,
            r.head,
            r.origin.as_str()
        );
    }
    let car = car8;
    let continuation = r.continuation_head.as_deref().map_or_else(
        || "unobserved".to_string(),
        |head| format!("{head}   (the forge branch, independently observed and rechecked)"),
    );
    format!(
        "== REPAIR — this packet's car came back from review with CHANGES; repair it on its \
         own branch ==\n\n\
         car:     {}\n\
         branch:  {}\n\
         judgement head: {}   (the reviewed/gated anchor)\n\
         continuation head: {}\n\
         review:  agent-run {}\n\n\
         The review's findings, verbatim from that run:\n\n{}\n\n\
         This run REPAIRS car {car}; it does not build the fix again (backlog 99b7ae76). So \
         rule 1's branch-from-origin/main does not apply: {adopt}; and confirm its head is \
         the continuation head above. If it differs, the branch moved after dispatch: build \
         nothing and report what you found. Keep all work at that continuation head, including \
         any failed repair; never reset or rebuild from the judgement head. An unobserved \
         continuation requires a fresh dispatch before checkout. {receipt}. \
         --started rechecks that continuation before admitting the worker. Commit the repair on top, push it, and gate the \
         new head with the same park flags and the `--hold` the TRUST BOUNDARY section \
         prints when there is one, so the green refreshes this car in place; `boss gate \
         --rebase` carries main in. Answer every blocking finding, and say in the report \
         which commit answers which.\n",
        r.car, r.branch, r.head, continuation, r.review, r.findings
    )
}

/// The whole verb against an explicit base — the seam the wire tests
/// go through. Returns the run and the prompt.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn dispatch_at(
    http: &crate::machine_http::MachineClient,
    base: &str,
    repo: &Path,
    packet_ref: &str,
    step_slug: Option<&str>,
    pulled: Option<&Pulled>,
    over: &Overrides,
    force: bool,
    actor: &str,
    owner: &str,
    host: &str,
    source: BriefSource<'_>,
) -> Result<Dispatched> {
    // No `--force-standard` here: the queue (`--next`) and the hook take
    // no why, so the urgent-first door is judged plainly on this seam.
    dispatch_to(
        http, base, repo, packet_ref, step_slug, pulled, over, force, None, actor, owner, host,
        source, None,
    )
    .await
}

/// [`dispatch_at`], and — when `launch` is given — for the harness the
/// step's model names rather than for the dispatching actor's own
/// (backlog 2f7b8c00; `crate::dispatch_launch`). The launch is PLANNED
/// here, before the claim, and the run is filed under the harness's
/// actor; starting the process is the caller's next act.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn dispatch_to(
    http: &crate::machine_http::MachineClient,
    base: &str,
    repo: &Path,
    packet_ref: &str,
    step_slug: Option<&str>,
    // The station the claim PULLS FROM, when this dispatch came out
    // of a queue (`--next`). Named on the claim, so the door checks
    // membership and capability against the queue the work was taken
    // from — a dispatch that names no station keeps today's claim. It
    // carries the walk that chose the packet, which the run records
    // (backlog c9dd306a); none means the caller named the packet.
    pulled: Option<&Pulled>,
    over: &Overrides,
    // Dispatch this packet even though a car carrying its fix has
    // already landed — the operator saying "the packet asks for more
    // than that car carried". `--next` never sets it: the queue is
    // exactly where nobody is reading each choice.
    force: bool,
    // `--force-standard --why`: take this STANDARD step although the
    // caller holds ready urgent work, with the why recorded on the
    // packet and the run before the claim (backlog 90bff1f3).
    force_standard: Option<&str>,
    actor: &str,
    owner: &str,
    host: &str,
    source: BriefSource<'_>,
    launch: Option<&crate::dispatch_launch::Request>,
) -> Result<Dispatched> {
    dispatch_to_with_content(
        http,
        base,
        repo,
        packet_ref,
        step_slug,
        pulled,
        over,
        force,
        force_standard,
        actor,
        owner,
        host,
        source,
        launch,
        None,
        crate::review_verdict::forge_sha,
    )
    .await
}

/// The claim a dispatch holds between the claim door's answer and its
/// run's create — the window in which a refusal used to say "needs
/// releasing" and leave the step held with no run to age it (backlog
/// 883936f1; the before-the-run half 130ecb26 noted).
struct HeldClaim {
    packet: String,
    step_id: String,
    slug: String,
    /// The holder the claim door's receipt named, when it named one.
    holder: Option<String>,
    /// Run named by the verified native claim's current source step.
    /// Its presence alone establishes no run outcome or release authority.
    recorded_run: Option<uuid::Uuid>,
    /// Whether this verb may hand it back: a claim it MADE (the step was
    /// READY before it); a step already held before the claim is left as
    /// it was found. On a printed dispatch it is handed back at once; on
    /// a handed prompt only once the hook has denied the Agent call that
    /// would have worked it ([`HandedRefusal`], design 11b9d856).
    release: bool,
}

/// [`dispatch_filing`], and a refusal in the claimed window answered in
/// ONE place: the claim it made is handed back, read back, and said
/// (backlog 883936f1). From the run's create on, the run's own cleanup
/// ([`end_unhanded_run`]) answers instead.
#[allow(clippy::too_many_arguments)]
async fn dispatch_to_with_content(
    http: &crate::machine_http::MachineClient,
    base: &str,
    repo: &Path,
    packet_ref: &str,
    step_slug: Option<&str>,
    pulled: Option<&Pulled>,
    over: &Overrides,
    force: bool,
    force_standard: Option<&str>,
    actor: &str,
    owner: &str,
    host: &str,
    source: BriefSource<'_>,
    launch: Option<&crate::dispatch_launch::Request>,
    content_base: Option<&str>,
    forge: impl Fn(&str) -> Result<String>,
) -> Result<Dispatched> {
    let native_claim = pulled
        .map(|pulled| pulled.native_claim(actor))
        .transpose()?
        .flatten();
    let mut held = native_claim.as_ref().map(|claim| HeldClaim {
        packet: claim["job_id"].as_str().unwrap_or_default().to_owned(),
        step_id: claim["id"].as_str().unwrap_or_default().to_owned(),
        slug: claim["spec_slug"].as_str().unwrap_or_default().to_owned(),
        // The holder the original names — the registered id when the
        // actor signs as an alias — since a release reads the step's
        // holder back against it (backlog 9bd65d7c).
        holder: claim["assignee_id"].as_str().map(str::to_owned),
        recorded_run: None,
        // Until its current source has been read, an original replay
        // might already belong to a filed run. Never release it blind.
        release: false,
    });
    let answer = dispatch_filing(
        http,
        base,
        repo,
        packet_ref,
        step_slug,
        pulled,
        over,
        force,
        force_standard,
        actor,
        owner,
        host,
        source,
        launch,
        content_base,
        &mut held,
        &forge,
    )
    .await;
    match (answer, held) {
        // A HANDED prompt's claim is handed back by the hook, AFTER its
        // deny (design 11b9d856): released here, the step could go to a
        // second builder while the agent this call starts works it.
        (Err(cause), Some(claim)) if matches!(source, BriefSource::Handed { .. }) => {
            Err(HandedRefusal::new(claim, None, actor, cause).into())
        }
        (Err(cause), Some(claim)) => {
            let api_at = |method: reqwest::Method, path: String, body: Option<Value>| {
                let signature = crate::identity::Signature::As(actor.to_string());
                async move {
                    crate::sor_client::api_at_signed(http, base, method, &path, body, signature)
                        .await
                }
            };
            Err(hand_back_unfiled_claim(&api_at, &claim, actor, cause).await)
        }
        (answer, _) => answer,
    }
}

/// The claim a refusal before any run was filed leaves, handed back the
/// way `boss step release` hands one back. A claim this verb cannot
/// verify for release needs reconciliation first (backlogs 883936f1, 68d70af5).
async fn hand_back_unfiled_claim<F, Fut>(
    api_at: &F,
    claim: &HeldClaim,
    by: &str,
    cause: anyhow::Error,
) -> anyhow::Error
where
    F: Fn(reqwest::Method, String, Option<Value>) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
{
    hand_back_unfiled_claim_read(api_at, claim, by, cause)
        .await
        .0
}

/// [`hand_back_unfiled_claim`], with what read back beside the refusal
/// — the hook's outcome carries it (review 6cc2ab86 of car 97fac683).
async fn hand_back_unfiled_claim_read<F, Fut>(
    api_at: &F,
    claim: &HeldClaim,
    by: &str,
    cause: anyhow::Error,
) -> (anyhow::Error, CleanedUp)
where
    F: Fn(reqwest::Method, String, Option<Value>) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
{
    let short = &claim.packet[..8.min(claim.packet.len())];
    let slug = &claim.slug;
    if !claim.release {
        let packet = &claim.packet;
        let holder = claim.holder.as_deref().unwrap_or("unknown");
        let run_read = match claim.recorded_run {
            Some(run) => {
                format!("read the recorded run first: boss job get {run}.")
            }
            None => "If the step names a run, read it with boss job get <run-id>.".to_owned(),
        };
        let release = step_release_command(packet, slug);
        let kept = cause.context(format!(
            "no run was filed and this dispatch did not release `{slug}` on {short} \
             (recorded holder: {holder}). Check the current step with boss job get {packet}. \
             {run_read} Only if you verify that you hold the current step and any run it names is finished or dead, \
             hand it back with {release}. Leave the claim held if either fact is unknown"
        ));
        return (kept, CleanedUp::default());
    }
    let why = format!(
        "boss dispatch claimed `{slug}` and refused before its run was created, so no run was \
         filed: {cause:#}"
    );
    let at = boss_clock_client::wall_now().to_rfc3339();
    let left = Claimed {
        packet: &claim.packet,
        step_id: &claim.step_id,
        holder: claim.holder.as_deref(),
        by,
        held: None,
    };
    let released = release_unhanded_claim(api_at, &left, None, &why, &at).await;
    let cleaned = CleanedUp {
        ended: false,
        released: matches!(released, Ok(Released::Done)),
    };
    let said = match released {
        Ok(Released::Done) => format!(
            "no run was filed, and the claim is handed back: `{slug}` on {short} is RELEASED — \
             ready, nobody's — read back (backlog 883936f1); dispatch again once the cause is \
             fixed"
        ),
        Ok(Released::LeftAsFound(found)) => {
            format!("no run was filed, and `{slug}` on {short} is left as found ({found})")
        }
        Err(e) => {
            format!(
                "no run was filed, and `{slug}` on {short} is NOT released ({e}) — release it: \
                 boss step release {short} --step {slug} --why 'its dispatch refused before any run was filed'"
            )
        }
    };
    (cause.context(said), cleaned)
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_filing(
    http: &crate::machine_http::MachineClient,
    base: &str,
    repo: &Path,
    packet_ref: &str,
    step_slug: Option<&str>,
    pulled: Option<&Pulled>,
    over: &Overrides,
    force: bool,
    force_standard: Option<&str>,
    actor: &str,
    owner: &str,
    host: &str,
    source: BriefSource<'_>,
    launch: Option<&crate::dispatch_launch::Request>,
    content_base: Option<&str>,
    held: &mut Option<HeldClaim>,
    forge: impl Fn(&str) -> Result<String>,
) -> Result<Dispatched> {
    use reqwest::Method;

    if over.resume_recovery
        && (pulled.is_some() || launch.is_some() || !matches!(source, BriefSource::Rendered))
    {
        bail!("--resume-recovery requires a named self-dispatch");
    }

    // Every call signed as the actor the verb resolved: the run is
    // theirs, and so is the claim.
    let api_at = |method: Method, path: String, body: Option<Value>| {
        let signature = crate::identity::Signature::As(actor.to_string());
        async move { crate::sor_client::api_at_signed(http, base, method, &path, body, signature).await }
    };

    let planned_run = pulled.map(Pulled::planned_run_id).transpose()?.flatten();
    if let Some(run_id) = &planned_run {
        match api_at(Method::GET, format!("/api/jobs/{run_id}"), None).await {
            Err(error) if format!("{error:#}").contains("-> 404 Not Found") => {}
            Err(error) => {
                *held = None;
                return Err(error.context(format!(
                    "reconciling native pull's planned run {run_id}; pending request retained"
                )));
            }
            Ok(existing) => {
                *held = None;
                // THE RETRY RECONCILES THE RUN'S PINS (review 2748d351 B3).
                // A create whose reply was lost, or a process killed after
                // the create committed, left this run standing with its
                // originals unpinned, and this retry is the door the
                // uncertain create names. So the originals the COMMITTED
                // record references are pinned here, before the refusal:
                // the pin door keeps the first pin, so a run already
                // pinned answers the same, and no second run is filed.
                let metadata = existing
                    .as_ref()
                    .map(|run| run.get("data").unwrap_or(run))
                    .and_then(|run| run.get("metadata"))
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let content = match content_base {
                    Some(content) => Ok(content.to_string()),
                    None => crate::tenant_publish::service_on_door(base, "content"),
                };
                let pins = match content {
                    Ok(content) => crate::dispatch_brief::pin_run_originals(
                        http, &content, actor, run_id, &metadata,
                    )
                    .await
                    .map(|pinned| {
                        format!(
                            "{} retained original(s) pinned as evidence of it",
                            pinned.len()
                        )
                    })
                    .unwrap_or_else(|e| format!("WARNING: {e:#}")),
                    Err(e) => format!(
                        "WARNING: its retained originals are NOT pinned: no content door ({e:#})"
                    ),
                };
                bail!(
                    "native pull's planned run {run_id} already exists ({pins}); reconcile and report that run before pulling again; nothing filed, claim retained"
                );
            }
        }
    }

    let id = crate::job::fetch_and_resolve(http, packet_ref).await?;
    let job = api_at(Method::GET, format!("/api/jobs/{id}"), None)
        .await?
        .context("the packet read returned no body")?;
    let kind = job
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("?")
        .to_string();
    let title = crate::envelope::job_title(&job).unwrap_or("?").to_string();
    let step = choose_step(&job, step_slug).map_err(|e| anyhow::anyhow!("{e}"))?;
    let slug = step
        .get("spec_slug")
        .and_then(Value::as_str)
        .context("the step has no spec_slug")?
        .to_string();
    let step_id = step
        .get("id")
        .and_then(Value::as_str)
        .context("the step has no id")?
        .to_string();
    let native_claim = pulled
        .map(|pulled| pulled.native_claim(actor))
        .transpose()?
        .flatten();
    if let Some(claim) = &native_claim {
        // The source step is held by the claimant the original names,
        // which `native_claim` has already judged to be this actor in
        // either spelling (backlog 9bd65d7c).
        if claim["job_id"] != id
            || claim["id"] != step_id
            || claim["spec_slug"] != slug
            || step["status"] != "active"
            || step["assignee_id"] != claim["assignee_id"]
        {
            bail!("native selection receipt disagrees with the current source step; nothing filed");
        }
        if let Some(held) = held.as_mut() {
            let edge = step
                .pointer(&format!("/metadata/{}", boss_jobs::agent_runs::EDGE_KEY))
                .filter(|edge| !edge.is_null());
            held.release = matches!(source, BriefSource::Rendered) && edge.is_none();
            held.recorded_run = edge
                .and_then(Value::as_str)
                .and_then(|run| uuid::Uuid::parse_str(run).ok());
        }
    }

    // THE HOSTING DOOR (a479faf7): a packet that declares the paths its
    // change will touch is judged against the instance's edit level
    // before named dispatch claims. A native pull already holds a
    // verified claim, so let the handback report what remains on refusal.
    // A packet declaring none is admitted; the gate judges the diff
    // with the same predicate.
    let paths = declared_paths(&job);
    if !paths.is_empty()
        && let Some(level) = edit_level_at(http, base).await?
        && let Some(why) = level_refusal(&id[..8], &slug, &level, &paths)
    {
        if native_claim.is_some() {
            bail!("{why}");
        }
        bail!("{why} — nothing claimed, nothing filed");
    }

    // Retain the discarded-prompt door (d268b260) for named dispatch.
    // Native station pulls check stdout in next, before acquiring work.
    if let Some(why) = discarded_stdout_refusal() {
        bail!("{why}");
    }
    if kind == boss_jobs::regions::CAR_KIND && slug == boss_jobs::car::REVIEW_SLUG {
        crate::steps::Wire::at(
            base.to_string(),
            Some(crate::identity::Caller {
                id: actor.to_string(),
                source: crate::identity::Source::Env,
            }),
        )?
        .refuse_collected_car(&job, "boss dispatch --step review")
        .await?;
    }
    if let Some(why) = unheld_review_refusal(&kind, &slug, step) {
        bail!("{why}");
    }

    // THE DECIDED-REVIEW DOOR (backlog 80d1c8f5): a held car's review
    // whose last reviewer already recorded a verdict at the head the
    // hold stands at is refused before the claim — a second reviewer
    // there re-judges an unmoved tree. `--force` re-reviews it on the
    // record. Best-effort on the READ only, like the landed-work door
    // below: an unreadable prior run is SAID and the dispatch proceeds.
    let mut rereview = None;
    if kind == boss_jobs::regions::CAR_KIND
        && slug == boss_jobs::car::REVIEW_SLUG
        && let Some(prior) = boss_jobs::car_release::reviewer_of_record(&job)
    {
        match api_at(Method::GET, format!("/api/jobs/{prior}"), None).await {
            Ok(Some(run)) => {
                if let Some(d) = review_already_decided(&job, &run) {
                    if !force {
                        // A native pull already acquired its claim. Let its
                        // handback report what happened to that claim.
                        let reason = decided_review_refusal(&job, &d);
                        if native_claim.is_some() {
                            bail!("{reason}");
                        }
                        bail!("{reason} This call left nothing claimed and no run filed.");
                    }
                    eprintln!(
                        "boss dispatch: review run {} already judged {:?} at head {} — \
                         re-reviewed on --force, recorded on the run as `rereview` (80d1c8f5)",
                        &d.review[..d.review.len().min(8)],
                        d.verdict,
                        &d.head[..d.head.len().min(12)]
                    );
                    rereview = Some(d);
                }
            }
            Ok(None) => eprintln!(
                "boss dispatch: the review step's last run {prior} answered no body — the \
                 decided-review door is not judged for this dispatch"
            ),
            Err(e) => eprintln!(
                "boss dispatch: could not read the review step's last run {prior} ({e:#}) — \
                 the decided-review door is not judged for this dispatch"
            ),
        }
    }

    // THE LANDED-WORK DOOR (a7837d81): a packet a merged car already
    // names is refused BEFORE the claim, for the same reason the
    // hosting door above is — an agent that has claimed a step has
    // already started spending. Best-effort on the READ only: a jobs
    // API that cannot answer this one query must not stop a dispatch
    // it would otherwise admit, so an unreadable read lets the dispatch
    // proceed. What is never best-effort is the verdict: a page that DID
    // come back and names a landed car refuses. And the fallback is
    // SAID, not silent: an answer that is not a list (a proxy's login
    // page) used to read as "no car names this packet" through the old
    // empty-reading rows helper, which is a clean door that never looked
    // (backlog 7b7e0529).
    //
    // A REPAIR IS NOT A DUPLICATE (backlog 99b7ae76): an open car whose
    // newest review asked for changes at the head it stands at cannot
    // land without a repair on its own branch, so the in-flight door
    // admits the dispatch as that repair instead of refusing it, and the
    // brief and the run carry the car, head, review and findings. Any
    // other open car is refused as before, now saying why it is not one.
    //
    // `--force` SKIPS THE REFUSALS, NEVER THE READ (backlog f2b4385a):
    // the whole block used to sit under `if !force`, so a forced dispatch
    // onto a car owed a repair briefed the builder without the car, its
    // head or the findings. The repair is judged by the one read `boss
    // brief` also calls ([`read_item_cars`]), forced or not.
    //
    // A DELIVERY READ BACK IS NO BUILD (backlog c84fffc5, 154092f7): these
    // doors are not asked of it, and it takes no repair. The cars that
    // name the item still reach its brief, under ALREADY NAMED below.
    let mut repair = None;
    let judged = if is_delivery_read_back(&job, step) {
        None
    } else {
        Some(read_item_cars(&id, |path| api_at(Method::GET, path, None), &forge).await)
    };
    match judged {
        None => eprintln!(
            "boss dispatch: `{slug}` reads a delivery back and builds nothing, so a landed or \
             in-flight car does not refuse it and none is this run's repair (c84fffc5)"
        ),
        Some(Ok(read)) => {
            let held_at = stands_at(&job);
            if !force && let Some(why) = landed_work_refusal(&id, &read.cars, &held_at) {
                return Err(CarriedByACar::new(&id, why).into());
            }
            // An open partial car listing that could not be read in full
            // is NOT "no partial car" (review 2170bf0a B1): its tail may
            // hold the car owed a repair, and a fresh build beside it is
            // the duplicate 390f9e55 exists to stop. Judged AFTER the
            // landed door, which the closing cars still decide.
            if let Some(why) = &read.unread_partials {
                let line = unread_partials_line(&id, why);
                if !force {
                    let said = format!(
                        "{line}.\n  Dispatch again once that read answers in full, or:\n    \
                         boss dispatch {} --force\n      \
                         to build without judging the item's partial cars",
                        &id[..id.len().min(8)]
                    );
                    return Err(CarriedByACar::new(&id, said).into());
                }
                eprintln!("boss dispatch --force: {line}");
            }
            // A failed car or reviewer read is NOT "not owed" (review
            // 097cb662 B1): forced, it is said, never swallowed.
            let (owed, said) = in_flight_door(&id, read.in_flight, force)
                .map_err(|why| CarriedByACar::new(&id, why))?;
            if let Some(line) = said {
                eprintln!("{line}");
            }
            repair = owed;
        }
        Some(Err(e)) => eprintln!(
            "boss dispatch: could not read the cars that name {id} ({e:#}) — neither the \
             landed-work door nor a repair is judged for this dispatch"
        ),
    }

    // THE URGENT-FIRST DOOR (backlog 90bff1f3): a STANDARD step is
    // refused, before the claim, while the caller holds ready urgent work
    // it could start instead — `crate::urgent_first` says what counts and
    // why. Judged on a rendered dispatch only (the verb and `--next`): a
    // dispatch the PreToolUse hook makes cannot refuse, since the hook
    // exits 0 whatever this answers. `--force-standard` passes it, and
    // its why is written to the packet just before the claim — after the
    // doors below that can still refuse (review e22dd1c6) — so the
    // override exists only with its record; a write that fails refuses.
    // A car is judged at its item's rank when that is better (F1). A
    // CHANGES repair ranks one level higher, capped at urgent. A review owed
    // on a car while the held pile is at its policy bound ranks as urgent
    // (`crate::owed_review`, backlog 544984e5).
    let mut urgent_override = None;
    let mut urgent_passed = None;
    if matches!(source, BriefSource::Rendered) {
        use crate::urgent_first::{self as uf, Verdict};
        // The exits' row and the employee registry are other services of
        // the same machine door (3eb1d84d); every other read is the jobs
        // API's.
        let get = |path: String| {
            let signature = crate::identity::Signature::As(actor.to_string());
            async move {
                let at = match uf::service_of(&path) {
                    Some(service) => crate::tenant_publish::service_on_door(base, service)?,
                    None => base.to_string(),
                };
                crate::sor_client::api_at_signed(http, &at, Method::GET, &path, None, signature)
                    .await
            }
        };
        let ranked = match uf::rank(&get, &job).await {
            Ok(rank) => {
                let (rank, said) =
                    crate::owed_review::door_rank(&get, rank, &kind, &slug, &id, repair.as_ref())
                        .await;
                if let Some(line) = said {
                    eprintln!("{line}");
                }
                Ok(rank)
            }
            Err(why) => Err(why),
        };
        let verdict = match ranked {
            Ok(rank) if rank < 2 => {
                if force_standard.is_some() {
                    eprintln!(
                        "boss dispatch: {} is {} work — --force-standard overrides nothing and \
                         records nothing",
                        &id[..8],
                        uf::word(rank)
                    );
                }
                None
            }
            Ok(_) => Some(uf::judge(&get, &id).await),
            Err(why) => Some(Verdict::Unread(format!("the rank of {}: {why}", &id[..8]))),
        };
        if let Some(verdict) = verdict {
            match (&verdict, force_standard) {
                // N1 (review 94c4bb83): a clear door still says the
                // urgent rows it skipped and why — a decided review's
                // skip names the release or repair that IS owed.
                (Verdict::Clear { skipped }, force) => {
                    if let Some(said) = uf::admitted(skipped) {
                        eprintln!("{said}");
                    }
                    urgent_passed = uf::passed(skipped);
                    if force.is_some() {
                        eprintln!(
                            "boss dispatch: nothing urgent is ready for you — --force-standard \
                             overrides nothing and records nothing"
                        );
                    }
                }
                (Verdict::Unread(why), _) => {
                    // A native pull already holds a claim. Its handback
                    // reports whether the claim was released or retained.
                    let no_claim_note = if native_claim.is_none() {
                        "; nothing claimed, nothing filed"
                    } else {
                        ""
                    };
                    bail!(
                        "boss dispatch: the urgent-first door could not judge this dispatch ({why}) \
                         — refused{no_claim_note} (c4153946)"
                    );
                }
                (
                    Verdict::Holding {
                        who,
                        urgent,
                        skipped,
                    },
                    None,
                ) => bail!(
                    "{}",
                    uf::refusal(
                        &id,
                        &slug,
                        who,
                        urgent,
                        skipped,
                        boss_clock_client::wall_now()
                    )
                ),
                (Verdict::Holding { .. }, Some(_)) => {}
            }
            if let Some(why) = force_standard
                && !matches!(verdict, Verdict::Clear { .. })
            {
                urgent_override = Some(uf::note(&slug, actor, why, &verdict));
            }
        }
    }

    // WHAT IS ALREADY NAMED (7562d7a0, 65a753b7): the door above refuses
    // only on a car naming this packet as its item. A fix filed under the
    // packet's PARENT, or landed as `partial_item` pieces, passed it and
    // cost three runs on 2026-09-24/25 — but neither is a verdict (see
    // `prior_work`), so it is read here, SAID before the claim, and put
    // in front of the builder rather than refused. Forced or not: a
    // forced dispatch is exactly "build the rest", and the rest is
    // measured against what landed.
    let prior = match crate::prior_work::item_of(&job) {
        Some(item) => {
            let cars =
                crate::prior_work::read_cars(item, |path| api_at(Method::GET, path, None)).await;
            Some(crate::prior_work::assemble(repo, item, cars))
        }
        None => None,
    };
    if let Some(line) = prior.as_ref().and_then(crate::prior_work::warning) {
        eprintln!("{line}");
    }

    // The block: the packet's projection, else the active row's step,
    // both through the ONE reader `boss brief` also asks (dacee8cc).
    // Asked first with no row in hand, so the row is read only when
    // the step cannot answer alone. The row is KEPT when it is read,
    // because the brief dates the step's procedure against the same
    // row (794e8d61) and one dispatch should read it at most once.
    let (block, row_already_read) = match settings_for(step, None) {
        Some(b) => (b, None),
        None => {
            let row = api_at(Method::GET, format!("/api/workflows/{kind}"), None)
                .await
                .with_context(|| format!("reading the {kind} Workflow row for its agent block"))?;
            let block = settings_for(step, row.as_ref()).ok_or_else(|| {
                let why = row
                    .as_ref()
                    .and_then(|r| pinned_skew_refusal(&job, step, r))
                    .unwrap_or_else(|| {
                        let owner = row
                            .as_ref()
                            .and_then(|r| r.get("owning_team"))
                            .and_then(Value::as_str);
                        no_block_refusal_in(repo, &kind, &slug, owner)
                    });
                anyhow::anyhow!("{why}")
            })?;
            (block, row)
        }
    };
    let settings = resolve(block, over).map_err(|e| anyhow::anyhow!("{e}"))?;

    if matches!(source, BriefSource::Handed { .. }) {
        hook_definition_compatibility(repo, &settings)?;
    }

    // THE VENUE DOOR (10b07b73; the tenant lane, 6a34e9bc): where the
    // deliverable lives decides which profile the run is briefed under —
    // a car-lane block on a tenant-repo packet is briefed as the tenant
    // builder — or refuses, here: the first point the profile is known,
    // and still before the claim.
    let venue = venue_in(repo, &job, &slug, &settings.profile)?;
    if venue.profile != settings.profile {
        eprintln!(
            "boss dispatch: packet {}'s deliverable is in {} (metadata.{TENANT_REPO_KEY}) — `{slug}` \
             declares `{}`, briefed as `{}` in the tenant lane",
            &id[..8],
            venue.tenant.as_ref().map_or("?", |t| t.repo.as_str()),
            settings.profile,
            venue.profile
        );
    }
    let settings = Settings {
        profile: venue.profile.clone(),
        ..settings
    };

    // THE LAUNCH IS PLANNED BEFORE THE CLAIM (2f7b8c00): which harness
    // runs this model, whether `boss` can start it, whether it has a
    // sandbox for this profile, whether its executable is here. Each is
    // a refusal while nothing is claimed or filed.
    let plan = match launch {
        Some(request) => Some(Box::new(
            crate::dispatch_launch::plan_at(http, base, repo, actor, &settings, request).await?,
        )),
        None => None,
    };
    // WHO THE RUN SIGNS AS: the harness's own actor when one is launched
    // for it, else the actor running this verb, as before.
    let run_agent = plan.as_ref().map_or(actor, |p| p.harness.actor.as_str());

    // THE OPEN-RUN DOOR (backlog 883936f1; 47287631, 2f992323): a step
    // whose edge names a run that is still OPEN is refused, naming it,
    // before anything is claimed or filed. The claim door cannot be the
    // judge: it admits the holder's re-claim of an ACTIVE step, which is
    // how four dispatches on 68a8726e (2026-11-09) each filed a run, and
    // took a robots:opus slot, beside open run d659981f. Every source,
    // the hook's included: a refusal there files nothing, where an
    // admission files the duplicate. A 404 also hides a run outside
    // the caller's read scope, so every failed read refuses, naming
    // the release that clears an independently established stale edge.
    if let Some(edge) = step
        .pointer(&format!("/metadata/{}", boss_jobs::agent_runs::EDGE_KEY))
        .and_then(Value::as_str)
        .filter(|r| !r.trim().is_empty())
    {
        match api_at(Method::GET, format!("/api/jobs/{edge}"), None).await {
            Ok(Some(open)) => {
                if let Some(why) = open_run_refusal(&id, &slug, &open) {
                    bail!("{why}");
                }
            }
            answer => {
                let said = match answer {
                    Err(e) => format!("{e:#}"),
                    _ => "the read returned no body".to_string(),
                };
                bail!(
                    "`{slug}` on {} names run {edge}, and boss dispatch could not read it \
                     ({said}) — refused rather than file a second run beside one it cannot \
                     see (883936f1); nothing was claimed and nothing was filed. If that run \
                     no longer exists, clear the edge: boss step release {} --step {slug} \
                     --why 'its run {edge} does not read'",
                    &id[..8],
                    &id[..8]
                );
            }
        }
    }

    // Said before it is asked again (design 44e1e770 C3); it refuses
    // nothing, since the claim door is the only judge of room.
    if let Some(held) = boss_jobs::held_for_resources::reading(step) {
        eprintln!("boss dispatch: `{slug}` on {} is {held}", &id[..8]);
    }

    // THE URGENT-FIRST OVERRIDE'S RECORD, written here, after every door
    // above that can still refuse (the block, the venue, the launch plan)
    // and just before the claim — it was written before them, so a
    // dispatch they refused left a note for an override that never took
    // effect (review e22dd1c6). The note says it precedes the claim.
    if let Some(record) = &urgent_override {
        use crate::urgent_first as uf;
        api_at(
            Method::PATCH,
            format!("/api/jobs/{id}/metadata"),
            Some(json!({ uf::NOTE_KEY: record })),
        )
        .await
        .with_context(|| {
            format!(
                "recording --force-standard's why on {} — refused: an override is taken only \
                 with its record, and nothing is claimed",
                &id[..8]
            )
        })?;
        eprintln!(
            "boss dispatch: URGENT FIRST overridden for `{slug}` on {} — the why is on its `{}` \
             and will ride the run as `{}`",
            &id[..8],
            uf::NOTE_KEY,
            uf::RUN_KEY
        );
    }

    // CLAIM FIRST. A step someone else holds is a refusal naming the
    // holder, and it must come before anything is filed. The ONE door,
    // the per-step one: it judges the step's authority and executor kind
    // and runs the budget reservation always (`boss_jobs::agent_budget` —
    // the block's budget against the actor's hour, before the CAS), so a
    // queued dispatch and a hand dispatch are gated by one rule. A pull
    // names no station on it ([`Pulled`], design 6e42c6de car 1).
    //
    // A LAUNCHED STEP IS CLAIMED FOR THE HARNESS'S ACTOR (review
    // b149c579, N2). The door judges the HOLDER's agents row — its
    // concurrency cap (a refusal) over the open runs filed under it, and
    // its hourly budget (a reading on the log since e6b2066f) — and a
    // claim for oneself made the holder the coordinator: a run filed under
    // agent-codex was capped by agent-claude's row and priced against
    // agent-claude's $40 hour, while agent-codex's own cap counted runs it
    // was never asked about and its $10 hour was read by no claim at all.
    // The door's `claimed_for` (design 611fbffd)
    // installs the nominee and judges the caller's `step-assign`; it
    // refuses a station beside it, and no claim here names one. It
    // takes a READY step from the coordinator's nomination, never an
    // ACTIVE one: a step the coordinator already holds is refused 409
    // naming it, nothing filed, and the hand-over is a release first —
    // which the refusal now names when the holder is the caller
    // ([`release_first`], backlog 5487223c).
    let mut query: Vec<String> = Vec::new();
    let claimed_for = plan.as_ref().map(|p| p.harness.actor.as_str());
    if let Some(nominee) = claimed_for {
        query.push(format!(
            "claimed_for={}",
            percent_encoding::utf8_percent_encode(nominee, crate::job::QUERY_VALUE)
        ));
    }
    let door = if over.resume_recovery {
        boss_jobs::recovery_hold::RESUME_RECOVERY_CLAIM_SUFFIX
    } else {
        "claim"
    };
    let mut claim_path = format!("/api/jobs/{id}/steps/{step_id}/{door}");
    if !query.is_empty() {
        claim_path.push('?');
        claim_path.push_str(&query.join("&"));
    }
    let claimed = if let Some(claim) = &native_claim {
        if claimed_for.is_some() {
            bail!(
                "a native station pull claims as its own actor; it cannot launch as another executor"
            );
        }
        Ok(Some(claim.clone()))
    } else {
        api_at(Method::POST, claim_path, None)
            .await
            .with_context(|| match claimed_for {
                Some(nominee) => format!(
                    "claiming `{slug}` on {} as {actor} FOR {nominee}, the launched run's actor",
                    &id[..8]
                ),
                None => format!("claiming `{slug}` on {} as {actor}", &id[..8]),
            })
    };
    // THE CALLER'S OWN ACTIVE HOLD NAMES THE RELEASE (backlog 5487223c):
    // the 409 named the holder and stopped there. When that holder is
    // the caller, the refusal says the one way through. The registry is
    // read only on this path, and only to recognise the caller's other
    // spelling; an unreadable registry leaves the refusal as it was.
    let claimed = match claimed {
        Err(e) => match claim_refusal(&e) {
            Some((holder, status)) if status == "active" => {
                let agents = if holder == actor {
                    Vec::new()
                } else {
                    api_at(Method::GET, "/api/agents".to_string(), None)
                        .await
                        .ok()
                        .and_then(|b| crate::train::rows(b).ok())
                        .unwrap_or_default()
                };
                if holder_is_caller(&holder, actor, &agents) {
                    // The run edge on the step this dispatch read before
                    // its claim (backlog f80d8024).
                    let run = step
                        .pointer(&format!("/metadata/{}", boss_jobs::agent_runs::EDGE_KEY))
                        .and_then(Value::as_str);
                    Err(e.context(release_first(&id[..8], &slug, &holder, run)))
                } else {
                    Err(e)
                }
            }
            _ => Err(e),
        },
        ok => ok,
    };
    let claimed = claimed?;
    // THE CLAIMED WINDOW OPENS (backlog 883936f1): until the run's create
    // answers, a refusal here leaves this claim with no run naming it, so
    // the caller hands it back ([`hand_back_unfiled_claim`]).
    if native_claim.is_none() {
        *held = Some(HeldClaim {
            packet: id.clone(),
            step_id: step_id.clone(),
            slug: slug.clone(),
            holder: claimed
                .as_ref()
                .and_then(|r| r.get("assignee_id"))
                .and_then(Value::as_str)
                .map(str::to_string),
            recorded_run: None,
            release: step.get("status").and_then(Value::as_str) == Some("ready"),
        });
    }
    let claim_receipt = claimed.context("the claim door returned no receipt")?;

    // The brief, rendered ONCE: it is the prompt and the record. The
    // hook hands the prompt the agent was already given, which is the
    // same fact from the other side.
    //
    // RENDERED AFTER THE CLAIM, FROM A RE-READ (backlog c8faa7f3). It
    // used to be rendered before, so its `now at` line said `ready`
    // while the agent reading it held a step the claim door had
    // already made `active` — a status one write out of date on every
    // dispatch there has ever been. The claim is the door's effect, so
    // the brief reads it back rather than assuming it.
    //
    // AND READ AS BYTES (design e72dc7c9): a packet whose pinned protocol
    // declares the bounded contract retains this exact response as its
    // snapshot, so the bytes are kept before anything parses them. One
    // read either way — the legacy brief is rendered from the same parse.
    // What the claim is now is said by the caller, which hands it back
    // (883936f1); the cause says only where it stopped.
    let needs_releasing = || {
        format!(
            "claimed `{slug}` on {} for {} and admitted no run",
            &id[..8],
            claimed_for.unwrap_or(actor)
        )
    };
    let mut bounded: Option<BoundedInputs> = None;
    let brief = match source {
        BriefSource::Rendered => {
            let raw = crate::sor_client::api_bytes_at_signed(
                http,
                base,
                &format!("/api/jobs/{id}"),
                crate::identity::Signature::As(actor.to_string()),
            )
            .await
            .with_context(|| {
                format!(
                    "claimed `{slug}` on {} for {} and then could not read the packet back \
                     to brief from",
                    &id[..8],
                    claimed_for.unwrap_or(actor)
                )
            })?;
            let claimed: Value = serde_json::from_slice(&raw).with_context(|| {
                format!(
                    "the packet read back after the claim is not JSON — {}",
                    needs_releasing()
                )
            })?;
            // The active Workflow row, so the brief can date the
            // procedure it is about to hand the agent (794e8d61) —
            // the copy the block already read when there is one, else
            // a best-effort read of its own. An unreachable read says
            // so in the brief; it never stops a dispatch the claim has
            // already made.
            let active = match row_already_read {
                Some(row) => Some(row),
                None => api_at(Method::GET, format!("/api/workflows/{kind}"), None)
                    .await
                    .ok()
                    .flatten(),
            };
            let trailer = crate::documents::supplied_trailer();
            // THE STEP THE CLAIM NAMES (backlog 4661a4a6): the slug
            // chosen above, never re-derived as the packet's first open
            // step — a car at `proven` and `landed-review` claimed the
            // review and briefed the proof.
            // Additional packet reads use the caller's scope. A launched
            // actor under a different identity gets member links only.
            let packet_evidence = crate::brief::packet_evidence_sections(
                Some(&claimed),
                &settings.profile,
                run_agent == actor,
                |path| api_at(Method::GET, path, None),
            )
            .await;
            let mut legacy = crate::brief::render_with(
                repo,
                Some(&claimed),
                Some(&slug),
                &settings.profile,
                active.as_ref(),
                trailer.as_deref(),
                prior.as_ref(),
                repair.as_ref(),
            )?;
            legacy.push_str(&packet_evidence);
            // WHICH CONTRACT (design e72dc7c9): the one the packet's PINNED
            // Workflow version declares. Declaring none is the legacy
            // whole START, exactly as before; a malformed declaration is a
            // refusal, never a quiet fallback.
            let declared = crate::start_inputs::declared_for(&claimed, active.as_ref(), |path| {
                api_at(Method::GET, path, None)
            })
            .await
            .with_context(needs_releasing)?;
            match declared {
                None => legacy,
                Some((declared, version)) => {
                    let eval = boss_jobs::execution_inputs::evaluate(&claimed, &declared);
                    let mut head = crate::brief::render_for(
                        repo,
                        Some(&claimed),
                        Some(&slug),
                        &settings.profile,
                        active.as_ref(),
                        trailer.as_deref(),
                        prior.as_ref(),
                        repair.as_ref(),
                        Some(&crate::start_inputs::listed(&eval)),
                    )?;
                    head.push_str(&packet_evidence);
                    bounded = Some(BoundedInputs {
                        snapshot: String::from_utf8(raw).with_context(|| {
                            format!("the packet snapshot is not UTF-8 — {}", needs_releasing())
                        })?,
                        declared,
                        version,
                        eval,
                        legacy,
                    });
                    head
                }
            }
        }
        BriefSource::Handed { prompt, .. } => prompt.to_string(),
    };

    let mut body = run_body(
        &id, &title, &slug, run_agent, &settings, host, &brief, owner,
    );
    body["metadata"]["claim_receipt"] = claim_receipt;
    if let Some(record) = urgent_override {
        body["metadata"][crate::urgent_first::RUN_KEY] = record;
    }
    if let Some(record) = urgent_passed {
        body["metadata"][crate::urgent_first::PASSED_KEY] = record;
    }
    body["metadata"][boss_jobs::agent_runs::SELECTED_BY_KEY] = selected_by(pulled, &id);
    if let Some(r) = &repair {
        body["metadata"]["repair"] = r.record();
    }
    if let Some(d) = &rereview {
        body["metadata"]["rereview"] = d.record();
    }
    // Who the claim door says holds the step, for the release below.
    let holder = body["metadata"]["claim_receipt"]["assignee_id"]
        .as_str()
        .map(str::to_string);
    if let Some(p) = &plan {
        body["metadata"]["harness"] = json!(p.harness.id);
        body["metadata"]["dispatched_by"] = json!(actor);
    }
    // A TENANT RUN SAYS SO ON ITS OWN PACKET (6a34e9bc): the repo and the
    // ref it branched from, as the instance declares them. `--report`
    // reads `tenant_repo` to know the run lands on a copied check rather
    // than a gate, and refuses a tenant branch named after the ref.
    if let Some(t) = &venue.tenant {
        body["metadata"][TENANT_REPO_KEY] = json!(t.repo);
        body["metadata"][TENANT_REF_KEY] = json!(t.reference);
    }
    // THE RUN RECORDS THE SESSION THAT DISPATCHED IT (backlog 02654d45):
    // the hook's when it handed the prompt, else the dispatching shell's
    // own — never only what a prompt's wording let the hook find. Which
    // of the two supplied it rides beside it (review 08686447).
    let handed = match source {
        BriefSource::Handed { session, .. } => session,
        BriefSource::Rendered => None,
    };
    let supplied = crate::dispatch_session::supplied();
    let linked = crate::dispatch_session::for_the_run(handed, supplied.as_deref(), |path| {
        api_at(Method::GET, path, None)
    })
    .await;
    if let Some(linked) = linked {
        linked.record(&mut body["metadata"]);
    }
    let content = match content_base {
        Some(base) => base.to_string(),
        None => crate::tenant_publish::service_on_door(base, "content")?,
    };
    // Read, never fatal: a lane that will not read has already been
    // refused by the rendered brief, and a handed prompt's dispatch is
    // not stopped over a control the caller can still set by hand.
    let isolation = Isolation::for_profile(repo, &settings.profile).ok();

    // A BOUNDED START IS COMPLETE BEFORE IT IS ADMITTED (design e72dc7c9).
    // Both whole originals — the packet GET's bytes and the full legacy
    // brief — are retained first, through the verified attachment door;
    // the run's id is chosen here so the START can carry its own-run
    // section and its manifest, and the brief the run records IS the START
    // the worker is handed, byte for byte. Over the bound it is refused,
    // naming what is too large, with nothing admitted.
    let admitted_start = match &bounded {
        None => None,
        Some(b) => {
            let run_id = planned_run
                .clone()
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            let snapshot =
                crate::dispatch_brief::retain_text_at(http, &content, actor, &id, &b.snapshot)
                    .await
                    .with_context(|| {
                        format!("retaining the packet snapshot — {}", needs_releasing())
                    })?;
            let legacy =
                crate::dispatch_brief::retain_text_at(http, &content, actor, &id, &b.legacy)
                    .await
                    .with_context(|| {
                        format!("retaining the legacy brief — {}", needs_releasing())
                    })?;
            let record = crate::start_inputs::record(
                &kind,
                b.version,
                &b.declared,
                &b.eval,
                snapshot,
                legacy,
            );
            let start = format!(
                "{brief}\n{}{}{}",
                run_section(&run_id, &settings, isolation),
                crate::start_inputs::receipt_line(&run_id, worker_root_suffix(isolation)),
                crate::start_inputs::originals_section(&run_id, &record)
            );
            if let Some(why) = crate::start_inputs::bound_refusal(&start, &b.eval, &record) {
                bail!("{why}\n{}", needs_releasing());
            }
            body["id"] = json!(run_id);
            body["metadata"]["brief"] = json!(start);
            body["metadata"][crate::start_inputs::RUN_KEY] = record.clone();
            Some((run_id, start, record))
        }
    };
    if let Some(run_id) = &planned_run {
        body["id"] = json!(run_id);
    }
    let body = crate::dispatch_brief::retain_at(http, &content, actor, &id, body).await?;
    let retained = body["metadata"].clone();
    let created = api_at(Method::POST, "/api/jobs".to_string(), Some(body)).await;
    let created = match created {
        Err(error) if planned_run.is_some() => {
            // A lost create reply may already have admitted the run.
            // Its stable id and native request are durable; releasing
            // the source here would race that committed run.
            *held = None;
            return Err(error.context(format!("native run creation outcome uncertain for planned run {}; retry the same station pull to reconcile it and pin the originals it references; claim retained", planned_run.as_deref().unwrap_or_default())));
        }
        answer => answer,
    };
    let created = created?;
    // THE CLAIMED WINDOW CLOSES: once the create has answered success a
    // run may stand, so the step is no longer handed back blind — from
    // here the run's own cleanup answers a refusal (883936f1).
    *held = None;
    // On a HANDED prompt a refusal from here is still one after its
    // claim, so it goes back to the hook as a [`HandedRefusal`], which
    // denies the Agent call (review 6cc2ab86 of car 97fac683): returned
    // plain, the hook denied nothing, and the call worked a claimed step
    // with no run section.
    let handed_prompt = matches!(source, BriefSource::Handed { .. });
    let handed_claim = || HeldClaim {
        packet: id.clone(),
        step_id: step_id.clone(),
        slug: slug.clone(),
        holder: holder.clone(),
        recorded_run: None,
        release: true,
    };
    let identified = created
        .context("the run's create returned no body")
        .and_then(|created| {
            created
                .get("data")
                .unwrap_or(&created)
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .context("the run's create returned no id — refusing to call that dispatched")
        });
    let run_id = match identified {
        Ok(run_id) => run_id,
        // A success with no run it can name: one may stand, so the claim
        // is kept for reconciliation, never handed back blind.
        Err(e) if handed_prompt => {
            return Err(HandedRefusal::unidentified(handed_claim(), actor, e).into());
        }
        Err(e) => return Err(e),
    };
    if let Some((chosen, ..)) = &admitted_start
        && chosen != &run_id
    {
        let e = anyhow::anyhow!(
            "the run was admitted as {run_id}, not the {chosen} its bounded START names — it is \
             not startable under that START; {}",
            needs_releasing()
        );
        if handed_prompt {
            return Err(HandedRefusal::new(handed_claim(), Some(run_id), actor, e).into());
        }
        return Err(e);
    }
    // THE RUN'S ORIGINALS ARE PINNED TO IT (design 6ab85352 car 3's door,
    // backlog 4f8783fb): each brief, snapshot and selection original the
    // run now references is held against detach and the GC sweep. Only
    // now, once the create answered, because a pin is permanent; and not
    // fatal, because the run stands and a refusal from here would open
    // the half-open window below for a hold the run can still be given.
    // An unpinned original is SAID, by file and key, never skipped quietly.
    match crate::dispatch_brief::pin_run_originals(http, &content, actor, &run_id, &retained).await
    {
        Ok(pinned) if !pinned.is_empty() => eprintln!(
            "boss dispatch: {} retained original(s) pinned as evidence of run {}",
            pinned.len(),
            &run_id[..8.min(run_id.len())]
        ),
        Ok(_) => {}
        Err(e) => eprintln!("boss dispatch: WARNING: {e:#}"),
    }

    // THE HALF-OPEN WINDOW (backlog f8bed383, residue N9 of review
    // b149c579). From here until the prompt is handed over, every refusal
    // in [`hand_over`] used to return with the work step claimed and this
    // run open at `briefed`, `building` PENDING behind it — and nothing
    // ends that run: the silence clock ages only an OPEN building, no
    // rule ages `briefed`, and the reclaim waits for `building = died`.
    // So each such refusal now ends the run on its `refused` terminal and
    // releases the claim ([`end_unhanded_run`]) — exactly when no
    // executor holds the prompt: a printed dispatch that has not printed
    // it yet, or a launch, whose executor is the process this verb starts
    // only on success. A
    // printed prompt names this run, so a refusal after it keeps the run
    // to be finished (e381689d, deba68e8). A handed prompt's run is ended
    // too, but by the hook and only after it has denied the Agent call
    // ([`HandedRefusal`], design 11b9d856): ended here, its step could be
    // handed to a second builder while the agent the call starts works
    // it. A kept run nobody finishes is no longer forever: the briefed
    // clock ends it on `died` past the silence bound (backlog 130ecb26).
    let mut printed = false;
    let handed = hand_over(
        &api_at,
        http,
        base,
        repo,
        actor,
        &id,
        &step_id,
        &slug,
        &run_id,
        plan.as_deref(),
        &settings,
        &brief,
        admitted_start.as_ref(),
        source,
        &mut printed,
    )
    .await;
    let (prompt, building_assignee, isolation) = match handed {
        Ok(handed) => handed,
        Err(e)
            if run_after_refusal(source, printed, plan.is_some()) == RunAfterRefusal::Ended
                && handed_prompt =>
        {
            return Err(HandedRefusal::new(handed_claim(), Some(run_id.clone()), actor, e).into());
        }
        Err(e) if run_after_refusal(source, printed, plan.is_some()) == RunAfterRefusal::Ended => {
            // THE JOB'S OWN STEP SAYS IT IS HELD FOR RESOURCES (design
            // 44e1e770 C3): what the claim door said it asked and of
            // whom, and since when — kept from the step this dispatch
            // read before its claim, which cleared the record.
            let held = held_record(
                &e,
                step.pointer(&format!("/metadata/{}", boss_jobs::held_for_resources::KEY)),
                &boss_clock_client::wall_now().to_rfc3339(),
            );
            return Err(end_unhanded_run(
                &api_at,
                Unhanded {
                    packet: &id,
                    step_id: &step_id,
                    slug: &slug,
                    holder: holder.as_deref(),
                    run_id: &run_id,
                    by: actor,
                    held,
                },
                e,
            )
            .await);
        }
        Err(e) => return Err(e),
    };
    crate::dispatch_launch::say!(
        "boss dispatch: run {} open for `{slug}` on {} — {} bytes of prompt printed, \
         building as {run_agent} on {host}",
        &run_id[..8.min(run_id.len())],
        &id[..8],
        prompt.len()
    );
    Ok(Dispatched {
        run_id,
        prompt,
        subagent_type: definition_in(repo, &settings),
        isolation,
        building_assignee,
        settings,
        plan,
    })
}

/// THE HAND-OVER: everything from the run's edge to `briefed` completed,
/// split out of [`dispatch_to_with_content`] so that a refusal anywhere
/// in it is answered in ONE place (backlog f8bed383). `printed` says
/// whether the prompt reached stdout before it refused. Returns the
/// prompt, the run's building assignee, and the isolation it was read
/// under.
#[allow(clippy::too_many_arguments)]
async fn hand_over<F, Fut>(
    api_at: &F,
    http: &crate::machine_http::MachineClient,
    base: &str,
    repo: &Path,
    actor: &str,
    id: &str,
    step_id: &str,
    slug: &str,
    run_id: &str,
    plan: Option<&crate::dispatch_launch::Plan>,
    settings: &Settings,
    brief: &str,
    admitted_start: Option<&(String, String, Value)>,
    source: BriefSource<'_>,
    printed: &mut bool,
) -> Result<(String, Option<String>, Option<Isolation>)>
where
    F: Fn(reqwest::Method, String, Option<Value>) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
{
    use reqwest::Method;

    // THE EDGE (backlog dd6d44b7). The claimed step now SAYS which run
    // is executing it. Nothing on a packet said so before: the run
    // names its packet and step (`metadata.packet` / `metadata.step`)
    // and the packet named nothing back, so the crew board's BUILDING
    // lane had to INFER the run from a branch with no gate-run behind
    // it, and no rule could reach from a step completing to the run
    // that did the work. It rides the step rather than the job because
    // one packet hosts a run PER STEP — the page march dispatches
    // `measure` and `file` on the same page-audit — so one job-level
    // key could not name which.
    //
    // Written before the prompt is printed, and fatal if it fails: a
    // run whose step carries no edge is one that can never be
    // delivered. No clock would have aged it either — its `building`
    // never opens — so the refusal ends the run and releases the step
    // (the half-open window above).
    api_at(
        Method::PATCH,
        format!("/api/jobs/{id}/steps/{step_id}/metadata"),
        Some(executing_run_patch(run_id)),
    )
    .await
    .with_context(|| {
        format!(
            "writing the run edge onto `{slug}` on {} — run {} is filed and the step is claimed",
            &id[..8],
            &run_id[..8.min(run_id.len())]
        )
    })?;

    // A 201 is a claim; the read-back is the fact — and the step ids
    // only exist once the packet does.
    let run = api_at(Method::GET, format!("/api/jobs/{run_id}"), None)
        .await?
        .context("filed a run the API will not read back")?;
    let briefed = crate::envelope::steps(&run)
        .into_iter()
        .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some(BRIEFED_SLUG))
        .cloned()
        .with_context(|| format!("run {run_id} has no `{BRIEFED_SLUG}` step"))?;
    let briefed_id = briefed
        .get("id")
        .and_then(Value::as_str)
        .context("the briefed step has no id")?
        .to_string();

    // A BOUNDED RUN'S RECORD ROUND-TRIPS BEFORE ITS START IS OFFERED
    // (design e72dc7c9), and its building step then asks for the receipt
    // that names this exact START and manifest — schema 3, which a CLI
    // that cannot state that refuses rather than acknowledging a START it
    // never offered.
    if let Some((_, start, record)) = admitted_start {
        bind_bounded_start(api_at, run_id, &run, start, record).await?;
    }

    // THE RUN'S BUILDING BELONGS TO THE RUN'S AGENT (2f7b8c00). Placed
    // now, while `building` is still PENDING behind `briefed`, so it is
    // born placed.
    //
    // NOBODY ELSE PLACES IT (review fb32661d, P1, on car 424329a5). A
    // miss used to be SAID and passed on (review f7f0b689, N4): "the
    // dispatcher service nominates it, as before". That matchmaker is
    // retired (e1eaf72b), so a printed run whose building is unplaced
    // would hand out a START its own `--started` refuses — it claims only
    // a building nominated to the run's actor. A miss is now a REFUSAL,
    // printed or launched alike, made before the prompt exists, naming
    // the run and the claimed step; the caller ends that run and releases
    // the claim ([`end_unhanded_run`]), or names what is owed when the
    // prompt was handed.
    let run_short = &run_id[..8.min(run_id.len())];
    let unhanded = if plan.is_some() {
        "nothing was launched"
    } else {
        "the prompt was not printed"
    };
    let not_placed = |with: &str| {
        format!(
            "run {run_short} is filed and `{slug}` on {} is claimed, and its building step could \
             not be placed with {with} — no executor can start a run whose building nobody \
             holds, so {unhanded}",
            &id[..8.min(id.len())]
        )
    };
    let nominee = match &plan {
        Some(p) => p.harness.actor.clone(),
        None => crate::dispatch_launch::agents_at(http, base, actor)
            .await
            .with_context(|| not_placed(&format!("{actor}'s registered id")))
            .and_then(|agents| {
                resolve_agent(&agents, actor).with_context(|| {
                    format!(
                        "{}: the agents registry names no single row for {actor}",
                        not_placed(actor)
                    )
                })
            })?,
    };
    nominate_building(&api_at, run_id, &run, &nominee)
        .await
        .with_context(|| not_placed(&nominee))?;
    let building_assignee = Some(nominee);

    // Read, never fatal: a lane that will not read has already been
    // refused by the rendered brief, and a handed prompt's dispatch is
    // not stopped over a control the caller can still set by hand.
    let isolation = Isolation::for_profile(repo, &settings.profile).ok();
    let prompt = match admitted_start {
        // The bounded START is the record, already whole.
        Some((_, start, _)) => start.clone(),
        None => {
            let mut prompt = format!("{brief}\n{}", run_section(run_id, settings, isolation));
            if crate::dispatch_started::expectation(&run).is_some() {
                use crate::start_inputs::RECEIPT_AFTER_CHECKOUT;
                let worker_root = worker_root_suffix(isolation);
                prompt.push_str(crate::start_inputs::receipt_cwd_guidance(worker_root));
                prompt.push_str(&format!(
                    "\nWorker receipt: after reading this ENTIRE START — and, {RECEIPT_AFTER_CHECKOUT} — run `BOSS_AGENT_RUN={run_id} boss dispatch {run_id} --started{worker_root}`. With --local-root, activated isolation first binds or adopts one worker for this run. When your own run's building step is READY and assigned to your running actor, the command then takes it through the claim door, which makes it ACTIVE; it then records the own-run receipt through the audited metadata merge door. A worker refusal claims nothing, and a claim refused after the worker was admitted retires that worker. The hand-off to the gate retires the worker (a red restarts as a fresh run), and --report retires one no gate took. A refused allocation is a stop, never a local fallback. Source reviewers use the same --local-root door from their own worktree before running candidate checks. It carries no timestamp and claims neither physical execution nor delivery. A coordinator claim, host or session cannot substitute; if the command refuses because the step is assigned to another actor or to nobody, report that blocker to the coordinator and claim nothing. Only this newly admitted declaration opts in; never repin an older run to add it.\n"
                ));
                prompt.push_str(crate::start_inputs::EARLY_CAR_GUIDANCE);
            }
            prompt
        }
    };
    // THE PROMPT IS PRINTED LAST (backlog 587f395a). It was printed here,
    // before `briefed` was recorded and before anyone held `building`, so
    // a refusal after it left a printed prompt naming a run nobody could
    // start — kept open to be finished, and with a bill on `building`, a
    // half-made run the silence clock would age out four hours later.
    // Now every write that can refuse comes first, `building`'s claim
    // among them, and a refusal ends the run with nothing printed.
    // A 2xx IS A CLAIM; THE READ-BACK IS THE FACT (backlog e381689d).
    // On run 6b6fe011 (2026-09-25) this merge answered 204, a concurrent
    // whole-row write erased the key 2 ms later, and the completing PUT
    // below was then refused "prompt_bytes: required field missing" —
    // leaving the run half-opened with nothing saying why. So the field
    // is read back before the status is sent; a miss is written once
    // more, and a second miss is refused by name with `briefed` still
    // open, never completed over a record it does not hold.
    let writes = briefed_writes(prompt.len());
    let mut unheld = None;
    for _ in 0..BRIEFED_ATTEMPTS {
        api_at(
            Method::PATCH,
            format!("/api/jobs/{run_id}/steps/{briefed_id}/metadata"),
            Some(writes.clone()),
        )
        .await
        .context("recording prompt_bytes on the run's briefed step")?;
        let now = api_at(Method::GET, format!("/api/jobs/{run_id}"), None)
            .await?
            .with_context(|| {
                format!("recorded prompt_bytes and could not read run {run_id} back")
            })?;
        let held = crate::envelope::steps(&now)
            .into_iter()
            .find(|s| s.get("id").and_then(Value::as_str) == Some(briefed_id.as_str()))
            .and_then(|s| s.get("metadata").cloned())
            .unwrap_or_else(|| json!({}));
        let (report, took) = crate::job::confirm_patch(&held, &writes);
        if took {
            unheld = None;
            break;
        }
        unheld = Some(report);
    }
    if let Some(report) = unheld {
        bail!(briefed_unheld_refusal(
            run_id,
            &briefed_id,
            &writes,
            &report,
            run_after_refusal(source, *printed, plan.is_some()),
        ));
    }
    // The completion races the same dispatcher writes the merge did
    // (run 9aa88562, 11:26:01Z: two within ~25 ms of `briefed` going
    // ready), and the jobs API now refuses the loser of such a race by
    // name instead of letting it erase the other write. A status-only
    // body carries nothing that can be stale, so exactly that refusal
    // is sent again — re-reading the run first, so a `briefed` the other
    // writer completed is taken as done and a field it erased is merged
    // back — up to BRIEFED_COMPLETE_ATTEMPTS times (one retry lost twice
    // on run ea76e79f, backlog deba68e8). Any other error, or the last
    // loss, stands. The error names whether the run is kept to finish
    // or ended; an ended run carries no finishing advice (c6a53e94).
    let mut attempt = 1;
    loop {
        let answer = api_at(
            Method::PUT,
            format!("/api/jobs/{run_id}/steps/{briefed_id}"),
            Some(completed()),
        )
        .await;
        let e = match answer {
            Ok(_) => break,
            Err(e) if lost_the_step_race(&e) && attempt < BRIEFED_COMPLETE_ATTEMPTS => e,
            Err(e) => {
                return Err(e.context(briefed_not_startable(
                    run_id,
                    prompt.len(),
                    attempt,
                    run_after_refusal(source, *printed, plan.is_some()),
                )));
            }
        };
        attempt += 1;
        // Step out of the writer's burst (~25 ms on 9aa88562) before
        // reading the step again.
        tokio::time::sleep(std::time::Duration::from_millis(25 << attempt)).await;
        let now = api_at(Method::GET, format!("/api/jobs/{run_id}"), None)
            .await?
            .with_context(|| format!("{e:#}; and could not read run {run_id} back"))?;
        let step = crate::envelope::steps(&now)
            .into_iter()
            .find(|s| s.get("id").and_then(Value::as_str) == Some(briefed_id.as_str()));
        if step
            .as_ref()
            .and_then(|s| s.get("status"))
            .and_then(Value::as_str)
            == Some("completed")
        {
            break;
        }
        let held = step
            .and_then(|s| s.get("metadata").cloned())
            .unwrap_or_else(|| json!({}));
        if !crate::job::confirm_patch(&held, &writes).1 {
            api_at(
                Method::PATCH,
                format!("/api/jobs/{run_id}/steps/{briefed_id}/metadata"),
                Some(writes.clone()),
            )
            .await
            .context("recording prompt_bytes again after a lost completion race")?;
        }
    }
    // BUILDING IS CLAIMED BEFORE THE PROMPT IS PRINTED (backlog 587f395a,
    // allocation item 1 of design 012822ea). It was claimed only at
    // `--started`, after the run was filed and the prompt printed, so a
    // claim the door refused — a pool exhausted, once `building` bills one
    // — stranded a run with its source step claimed. Now the claim the
    // worker's `--started` would make is made here, by the same signer
    // against the same nomination; a REFUSAL is returned before the print,
    // and the caller ends the run and releases the source step.
    // A printed dispatch only: a launch's building is the harness actor's
    // to claim, and a handed prompt's is its agent's, claimed at that
    // agent's own `--started` once the hook has handed the call on.
    if plan.is_none()
        && matches!(source, BriefSource::Rendered)
        && let Some(nominee) = building_assignee.as_deref()
    {
        claim_building(api_at, run_id, nominee).await?;
    }
    // A PROMPT THAT COULD NOT BE WRITTEN WAS NOT HANDED (backlog
    // 7fd39d1b): `print!` panicked on a closed stdout and exited 101 with
    // the run open and the step claimed. A failed write is a refusal
    // before `printed`, so the run is ended and the claim released; a
    // prompt cut short is not a prompt anyone can start from.
    if matches!(source, BriefSource::Rendered) {
        use std::io::Write as _;
        let mut out = std::io::stdout().lock();
        out.write_all(prompt.as_bytes())
            .and_then(|()| out.flush())
            .with_context(|| {
                format!(
                    "writing run {}'s prompt to stdout — it was not handed to anyone",
                    &run_id[..8.min(run_id.len())]
                )
            })?;
        *printed = true;
    }
    Ok((prompt, building_assignee, isolation))
}

/// Claim a run's `building` step for the actor `boss dispatch` placed it
/// with, through the claim door, before the prompt is printed (backlog
/// 587f395a). A 409 is a refusal, returned with the door's own body —
/// a pool's refusal says where the step now waits (`queued`). Any other
/// failure is SAID and left to the worker's `--started`, which claims
/// exactly as it always did: no evidence the door refused is not a
/// refusal, and a transport fault must not end a run the door may admit.
///
/// `--started` claims a READY nomination itself, BEFORE it asks for the
/// worker (backlog 5608c1a2: the worker door reads the host the claim
/// drew), and a building already ACTIVE for this actor is one it adopts,
/// so the two compose.
async fn claim_building<F, Fut>(api_at: &F, run_id: &str, nominee: &str) -> Result<()>
where
    F: Fn(reqwest::Method, String, Option<Value>) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
{
    // Read now: a bounded START writes its expectation after the first
    // read, and `briefed`'s completion is what opened `building`.
    let run = api_at(reqwest::Method::GET, format!("/api/jobs/{run_id}"), None)
        .await?
        .with_context(|| format!("run {run_id} would not read back before its building claim"))?;
    // The claim `--started` makes, and only where it would make it: a run
    // that declares no worker receipt is refused there before any claim
    // (review f7f0b689, N5), so it is not claimed here either.
    if crate::dispatch_started::expectation(&run).is_none() {
        return Ok(());
    }
    let Some(sid) = crate::envelope::steps(&run)
        .into_iter()
        .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some(BUILDING_SLUG))
        .and_then(|s| s.get("id").and_then(Value::as_str).map(str::to_string))
    else {
        bail!("run {run_id} has no `{BUILDING_SLUG}` step to claim");
    };
    match api_at(
        reqwest::Method::POST,
        format!("/api/jobs/{run_id}/steps/{sid}/claim"),
        None,
    )
    .await
    {
        Ok(_) => Ok(()),
        Err(e) => match conflict_body(&e) {
            Some(body) => Err(e.context(building_refusal(run_id, nominee, &body))),
            None => {
                crate::dispatch_launch::say!(
                    "boss dispatch: run {}'s `{BUILDING_SLUG}` was not claimed here ({e:#}) — the \
                     worker's --started claims it, as before",
                    &run_id[..8.min(run_id.len())]
                );
                Ok(())
            }
        },
    }
}

/// THE OPEN-RUN DOOR's verdict on the run a step's edge names (backlog
/// 883936f1; 47287631, 2f992323): the refusal when that run is still
/// OPEN, else `None`. ONE run per step, because the edge names one —
/// a second run moves it, and every reader that follows it (the gate's
/// source claim, the delivery rule, the reclaim) then loses the first
/// run while that run still holds its slot.
///
/// A run waiting on its gate retains the source step after building has
/// finished. A red gate ends its run `refused`, so the fresh run a red
/// restarts as passes. An open building run must finish or be ended on
/// the record before the same step can be dispatched again.
pub(crate) fn open_run_refusal(packet: &str, slug: &str, run: &Value) -> Option<String> {
    let status = run.get("status").and_then(Value::as_str).unwrap_or("?");
    if matches!(status, "closed" | "cancelled") {
        return None;
    }
    let run_id = crate::envelope::job_id(run).unwrap_or("?");
    if status != "open" {
        return Some(format!(
            "`{slug}` on {packet} names run {run_id}, whose status is {status} — refused \
             rather than assume it is terminal (883936f1). Nothing was claimed and nothing \
             was filed. Establish that this edge is stale before clearing it:\n  \
             boss step release {packet} --step {slug} --why 'its run {run_id} is independently confirmed stale'"
        ));
    }
    if awaiting_verdict(run) {
        return Some(format!(
            "`{slug}` on {} already carries run {run_id}, which is waiting on its gate verdict \
             after its `{BUILDING_SLUG}` step finished. A second run on this source step is refused. \
             Nothing was claimed and nothing was filed. Take other eligible work while the gate \
             records its verdict.",
            &packet[..8.min(packet.len())]
        ));
    }
    let building = crate::envelope::steps(run)
        .into_iter()
        .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some(BUILDING_SLUG));
    let b_status = building
        .and_then(|s| s.get("status"))
        .and_then(Value::as_str)
        .unwrap_or("absent");
    let held = building
        .and_then(|s| s.get("assignee_id"))
        .and_then(Value::as_str)
        .map(|h| format!(", held by {h}"))
        .unwrap_or_default();
    let end = match b_status {
        "active" => {
            format!("boss step complete {run_id} --step {BUILDING_SLUG} --field result=refused")
        }
        _ => format!("boss step complete {run_id} --step {REFUSED_SLUG}"),
    };
    Some(format!(
        "`{slug}` on {} already carries run {run_id}, which is OPEN — its `{BUILDING_SLUG}` \
         is {b_status}{held}. A second run on one step is refused (backlog 883936f1): it \
         moves the step's run edge off a live run, so that run's queued gate can never \
         claim its source again (2f992323) and its slot is held twice — four runs on \
         68a8726e, 2026-11-09. Nothing was claimed and nothing was filed. If run {} is \
         working, let it finish; if it is dead or unwanted, end it on the record, then \
         dispatch again:\n  {end}",
        &packet[..8.min(packet.len())],
        &run_id[..8.min(run_id.len())],
    ))
}

/// The body of a 409 the API answered, when `err` carries one.
fn conflict_body(err: &anyhow::Error) -> Option<Value> {
    const MARK: &str = "-> 409 Conflict: ";
    err.chain().find_map(|cause| {
        let text = cause.to_string();
        let (_, rest) = text.split_once(MARK)?;
        serde_json::Deserializer::from_str(rest)
            .into_iter::<Value>()
            .next()?
            .ok()
    })
}

/// PURE: what the work step records when the door refused this run's
/// `building` for want of a resource — the need the door answered beside
/// its refusal, read off the 409 and never composed here. `None` for any
/// other refusal, and for a door that names no need.
fn held_record(cause: &anyhow::Error, before: Option<&Value>, now: &str) -> Option<Value> {
    let body = conflict_body(cause)?;
    boss_jobs::held_for_resources::record(
        body.get(boss_jobs::held_for_resources::KEY)?,
        before,
        now,
    )
}

/// What a refused `building` claim says: who it was for, and — when the
/// door refused on a pool — which, with the door's numbers. It claims no
/// place in a line (design 3425caf6): the refused run is ended, and a
/// skipped step stands in none. All 518 refusals measured 2026-11-30 were
/// told "position 1 of 1" of a line that read empty.
pub(crate) fn building_refusal(run_id: &str, nominee: &str, body: &Value) -> String {
    let run_short = &run_id[..8.min(run_id.len())];
    let queued = &body["queued"];
    // A station share's numbers, when the door gave them (backlog 5608c1a2).
    let why = body["why"]
        .as_str()
        .map(|why| format!(" ({why})"))
        .unwrap_or_default();
    match queued["pool"].as_str() {
        Some(pool) => format!(
            "run {run_short}'s `{BUILDING_SLUG}` was refused for {nominee}: pool {pool} is \
             exhausted{why} — the prompt was not printed, so no worker holds a run it cannot \
             start. This run keeps no place in a line: when there is room, rank decides who goes \
             next (design 3425caf6). A capacity refusal is a queue, not a policy refusal: take \
             other ready work, and dispatch this again on a later turn (backlog a3bb1743)"
        ),
        None => format!(
            "run {run_short}'s `{BUILDING_SLUG}` was refused for {nominee} — the prompt was not \
             printed, so no worker holds a run it cannot start"
        ),
    }
}

/// Place a run's `building` step with `nominee` through the step PUT's
/// assignee-only body, and read it back.
///
/// WHY THE VERB DOES IT (backlog 2f7b8c00; the item's notes of
/// 2026-10-04). `agent-run`'s Building declares an authority role and no
/// model, so the dispatcher service's capability pick cannot see it and
/// its env-executor lane nominated EVERY run's Building to the one
/// configured executor, whoever the run belonged to: each Codex run
/// opened assigned to agent-claude and needed a hand's assignee PUT. The
/// env lane is right for the other model-less steps that depend on it
/// and is left alone; what was wrong is that a run's Building reached it
/// at all. A step that arrives with an assignee is never re-routed
/// (`born_placed` in the dispatcher), and a PENDING step may be placed,
/// so the run's own `agent` is written here before `briefed` completes
/// and opens it. The id is the REGISTERED one: the step PUT stores the
/// body as spelled, and the claim compares against the registered id.
///
/// A Building already open and placed elsewhere is left as it is — that
/// is a nomination someone made, and moving it is `boss step nominate`'s
/// act, with a reason.
async fn nominate_building<F, Fut>(
    api_at: &F,
    run_id: &str,
    run: &Value,
    nominee: &str,
) -> Result<()>
where
    F: Fn(reqwest::Method, String, Option<Value>) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
{
    let building = |job: &Value| {
        crate::envelope::steps(job)
            .into_iter()
            .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some(BUILDING_SLUG))
            .cloned()
    };
    let step =
        building(run).with_context(|| format!("run {run_id} has no `{BUILDING_SLUG}` step"))?;
    let holder = |s: &Value| {
        s.get("assignee_id")
            .and_then(Value::as_str)
            .filter(|h| !h.trim().is_empty())
            .map(str::to_string)
    };
    if holder(&step).as_deref() == Some(nominee) {
        return Ok(());
    }
    let status = step.get("status").and_then(Value::as_str).unwrap_or("?");
    if status != "pending" {
        bail!(
            "`{BUILDING_SLUG}` is already {status} and held by {}",
            holder(&step).unwrap_or_else(|| "nobody".into())
        );
    }
    let sid = step
        .get("id")
        .and_then(Value::as_str)
        .context("the building step has no id")?;
    api_at(
        reqwest::Method::PUT,
        format!("/api/jobs/{run_id}/steps/{sid}"),
        Some(json!({ "assignee_id": nominee })),
    )
    .await?;
    let after = api_at(reqwest::Method::GET, format!("/api/jobs/{run_id}"), None)
        .await?
        .context("the run read returned no body")?;
    match building(&after).as_ref().and_then(holder) {
        Some(h) if h == nominee => Ok(()),
        other => bail!(
            "the assignment answered success and `{BUILDING_SLUG}` reads back held by {}",
            other.unwrap_or_else(|| "nobody".into())
        ),
    }
}

/// What the rendered arm hands admission when the packet's pinned
/// protocol declares execution-inputs/v1 (design e72dc7c9): the snapshot's
/// exact text, the complete legacy brief, and the evaluation the bounded
/// packet section was rendered from.
struct BoundedInputs {
    snapshot: String,
    legacy: String,
    declared: boss_jobs::execution_inputs::Declaration,
    version: i64,
    eval: boss_jobs::execution_inputs::Evaluation,
}

/// The minutes a bounded run's worker has for its receipt: the bound its
/// building step already declares, else the agent-run row's 15.
const BOUNDED_START_MINUTES: i64 = 15;

fn worker_root_suffix(isolation: Option<Isolation>) -> &'static str {
    if isolation == Some(Isolation::Worktree) {
        " --local-root \"$PWD\""
    } else {
        ""
    }
}

/// Check that the filed run holds EXACTLY the bounded START and record it
/// was sent with, then put the schema-3 start expectation on its building
/// step and read that back. Any miss is a refusal naming the run, which is
/// filed and NOT startable: no prompt is offered over a record it does not
/// hold (design e72dc7c9 — the manifest round-trips before the prompt).
async fn bind_bounded_start<F, Fut>(
    api_at: &F,
    run_id: &str,
    run: &Value,
    start: &str,
    record: &Value,
) -> Result<()>
where
    F: Fn(reqwest::Method, String, Option<Value>) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
{
    let not_startable = |what: &str| {
        format!(
            "run {run_id} is filed but NOT startable under its bounded START: {what}. Its \
             prompt is not offered; dispatch reports its unhanded-run cleanup outcome below"
        )
    };
    let md = run.get("data").unwrap_or(run).get("metadata");
    if md.and_then(|m| m.get("brief")).and_then(Value::as_str) != Some(start)
        || md.and_then(|m| m.get(crate::start_inputs::RUN_KEY)) != Some(record)
    {
        bail!(not_startable(
            "its recorded brief or manifest does not read back exactly as sent"
        ));
    }
    let building = |job: &Value| {
        crate::envelope::steps(job)
            .into_iter()
            .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some(BUILDING_SLUG))
            .cloned()
    };
    let step = building(run).with_context(|| not_startable("it has no building step"))?;
    let sid = step
        .get("id")
        .and_then(Value::as_str)
        .with_context(|| not_startable("its building step has no id"))?;
    let minutes = step
        .get("metadata")
        .and_then(|m| m.get(crate::dispatch_started::EXPECTATION_KEY))
        .and_then(|e| e.get("minutes"))
        .and_then(Value::as_i64)
        .filter(|m| *m > 0)
        .unwrap_or(BOUNDED_START_MINUTES);
    let expectation =
        boss_jobs::execution_inputs::start_expectation(start, &record["manifest"], minutes);
    api_at(
        reqwest::Method::PATCH,
        format!("/api/jobs/{run_id}/steps/{sid}/metadata"),
        Some(json!({ (crate::dispatch_started::EXPECTATION_KEY): expectation })),
    )
    .await
    .with_context(|| not_startable("its building step's start expectation was not written"))?;
    let after = api_at(reqwest::Method::GET, format!("/api/jobs/{run_id}"), None)
        .await?
        .with_context(|| not_startable("it would not read back"))?;
    let held = building(&after)
        .and_then(|s| s.get("metadata").cloned())
        .and_then(|m| m.get(crate::dispatch_started::EXPECTATION_KEY).cloned());
    if held.as_ref() != Some(&expectation) {
        bail!(not_startable(
            "its building step does not hold the schema-3 start expectation written to it"
        ));
    }
    Ok(())
}

/// The run-packet key a run ended at dispatch carries: why, by whom,
/// when (backlog f8bed383).
pub(crate) const ENDED_AT_DISPATCH_KEY: &str = "ended_at_dispatch";

/// The agent-run terminal a run nobody was handed is ended on: an
/// aborted outcome, which the step PUT completes from any open state
/// (fd0f92ae) — `building` cannot be, behind a `briefed` never done.
const REFUSED_SLUG: &str = "refused";

/// What a refused hand-over left half-open: the claimed work step and
/// the run filed for it.
pub(crate) struct Unhanded<'a> {
    pub packet: &'a str,
    pub step_id: &'a str,
    pub slug: &'a str,
    /// The holder the claim door's receipt named, when it named one.
    pub holder: Option<&'a str>,
    pub run_id: &'a str,
    /// The actor running the verb, who signs the end and the release.
    pub by: &'a str,
    /// The resources the run was refused for want of, as the work step
    /// records them ([`held_record`]); none for any other refusal.
    pub held: Option<Value>,
}

/// The work step's half of what a refused dispatch holds — the claim
/// alone, with or without a run filed for it (backlog 883936f1).
pub(crate) struct Claimed<'a> {
    pub packet: &'a str,
    pub step_id: &'a str,
    /// The holder the claim door's receipt named, when it named one.
    pub holder: Option<&'a str>,
    /// The actor running the verb, who signs the release.
    pub by: &'a str,
    /// What the released step is held for ([`Unhanded::held`]).
    pub held: Option<&'a Value>,
}

impl Unhanded<'_> {
    fn claimed(&self) -> Claimed<'_> {
        Claimed {
            packet: self.packet,
            step_id: self.step_id,
            holder: self.holder,
            by: self.by,
            held: self.held.as_ref(),
        }
    }
}

/// A refusal on a HANDED prompt after its claim, returned with what it
/// left UNDONE (design 11b9d856, backlog 63639424). The hook writes its
/// PreToolUse deny first and only then calls
/// [`HandedRefusal::end_and_release`]. The order is the point: the hook
/// used to exit 0 whatever this verb answered, so the agent ran on the
/// step with no run section, and a release made before the deny would
/// hand that step to a second builder while the first works it. A deny
/// that cannot be written releases nothing; the run is then left to the
/// died and unreported clocks.
pub(crate) struct HandedRefusal {
    claim: HeldClaim,
    /// What the refusal left of the run.
    run: RunLeft,
    /// The actor running the verb, who signs the end and the release.
    by: String,
    cause: anyhow::Error,
}

/// What a handed refusal left of its run.
enum RunLeft {
    /// Refused before the run's create answered success: none stands.
    Unfiled,
    /// The run filed for the claim, by the id its create answered.
    Filed(String),
    /// The create answered success with no id this verb can name, so a
    /// run may stand that nothing here can end (review 6cc2ab86 of car
    /// 97fac683): the claim is KEPT for reconciliation, since handed back
    /// it could reach a second builder while that run is live.
    Unidentified,
}

/// What a refusal's cleanup READ BACK — not what it attempted (review
/// 6cc2ab86 of car 97fac683): the hook's outcome carries it, so it never
/// says released over a release write the jobs API refused.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CleanedUp {
    /// The run reads back ended on its `refused` terminal.
    pub ended: bool,
    /// The work step reads back released — ready, nobody's.
    pub released: bool,
}

impl HandedRefusal {
    fn new(claim: HeldClaim, run_id: Option<String>, by: &str, cause: anyhow::Error) -> Self {
        Self {
            claim,
            run: run_id.map_or(RunLeft::Unfiled, RunLeft::Filed),
            by: by.to_string(),
            cause,
        }
    }

    /// A refusal after a create that answered success with no run id
    /// ([`RunLeft::Unidentified`]).
    fn unidentified(claim: HeldClaim, by: &str, cause: anyhow::Error) -> Self {
        Self {
            claim,
            run: RunLeft::Unidentified,
            by: by.to_string(),
            cause,
        }
    }

    /// The packet whose step this dispatch claimed.
    pub(crate) fn packet(&self) -> &str {
        &self.claim.packet
    }

    /// The run filed for the claim, when one was and its id is known.
    pub(crate) fn run_id(&self) -> Option<&str> {
        match &self.run {
            RunLeft::Filed(run) => Some(run),
            RunLeft::Unfiled | RunLeft::Unidentified => None,
        }
    }

    /// Whether a run may stand that no id names: then nothing is ended
    /// or released, and the claim is kept for reconciliation.
    pub(crate) fn run_unidentified(&self) -> bool {
        matches!(self.run, RunLeft::Unidentified)
    }

    /// What refused, as the deny names it.
    pub(crate) fn cause(&self) -> &anyhow::Error {
        &self.cause
    }

    /// End the run and release the claim, exactly as a printed
    /// dispatch's refusal does at once ([`end_unhanded_run`], backlog
    /// f8bed383; [`hand_back_unfiled_claim`] before any run was filed,
    /// 883936f1) — or, for a run no id names, neither. Only the hook
    /// calls it, after its deny is written. The answer is the refusal
    /// with what was done, each act read back, or the command that
    /// finishes it; and what read back, for the hook's outcome.
    pub(crate) async fn end_and_release<F, Fut>(self, api_at: &F) -> (anyhow::Error, CleanedUp)
    where
        F: Fn(reqwest::Method, String, Option<Value>) -> Fut,
        Fut: std::future::Future<Output = Result<Option<Value>>>,
    {
        let Self {
            claim,
            run,
            by,
            cause,
        } = self;
        match run {
            RunLeft::Filed(run_id) => {
                let left = Unhanded {
                    packet: &claim.packet,
                    step_id: &claim.step_id,
                    slug: &claim.slug,
                    holder: claim.holder.as_deref(),
                    run_id: &run_id,
                    by: &by,
                    held: None,
                };
                end_unhanded_run_read(api_at, left, cause).await
            }
            RunLeft::Unfiled => hand_back_unfiled_claim_read(api_at, &claim, &by, cause).await,
            RunLeft::Unidentified => {
                let short = &claim.packet[..8.min(claim.packet.len())];
                let slug = &claim.slug;
                let kept = cause.context(format!(
                    "the run's create answered success with no run this verb can name, so a run \
                     may stand: nothing is ended or released, and `{slug}` on {short} stays \
                     claimed for reconciliation — find the agent-run naming {short} and end it \
                     before releasing: boss step release {short} --step {slug} --why 'its \
                     dispatch refused after its claim'"
                ));
                (kept, CleanedUp::default())
            }
        }
    }
}

impl std::fmt::Display for HandedRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let short = &self.claim.packet[..8.min(self.claim.packet.len())];
        let slug = &self.claim.slug;
        let left = match &self.run {
            RunLeft::Filed(run) => format!("run {} is filed and open", &run[..8.min(run.len())]),
            RunLeft::Unfiled => "no run was filed".to_string(),
            RunLeft::Unidentified => {
                "the run's create answered with no id, so a run may stand".to_string()
            }
        };
        write!(
            f,
            "{:#} — {left}, and `{slug}` on {short} is claimed: on a handed prompt nothing is \
             ended or released until the hook has denied the Agent call (design 11b9d856); by \
             hand: boss step release {short} --step {slug} --why 'its dispatch refused after its \
             claim'",
            self.cause
        )
    }
}

impl std::fmt::Debug for HandedRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl std::error::Error for HandedRefusal {}

/// THE RUN NOBODY WAS HANDED IS ENDED, AND ITS CLAIM RELEASED (backlog
/// f8bed383, residue N9 of review b149c579). Called on a refusal after
/// the run is filed and before any executor holds its prompt. The
/// review called the old answer "left open for the silence clock"; it was
/// worse, because no clock reaches it — `agent-run-dies-when-building-
/// is-silent` ages only an OPEN building, nothing ages `briefed`, and
/// `an-abandoned-step-is-reclaimed-when-its-run-died` waits for `died`.
/// That rule's own header names the hand this is: "`refused` is written
/// by a hand, and the hand that writes it is present and can release the
/// step in the same breath." The verb is that hand.
///
/// Since backlog 130ecb26 a clock does reach the run this verb KEEPS to
/// finish — a printed prompt whose `briefed` was refused: `agent-run-
/// dies-when-briefed-never-finishes` ends it on `died` four hours on and
/// its reclaim frees the step two hours after. That is the backstop for
/// a printed run nobody finishes; a run no executor holds is still ended
/// here, at once, because six hours of a held claim buys nothing.
///
/// Two acts, each read back, and each tried whatever the other answered,
/// because either alone is less wrong than neither: the reason onto the
/// run's packet and its `refused` terminal completed; then the work step
/// released the way `boss step release` does it — edge cleared and
/// evidence written through the merge door, then `ready` and nobody's —
/// but only while it is still the claim this dispatch made (active, the
/// receipt's holder, no other run's edge). The refusal is returned with what was done, or with the
/// command that finishes each act that did not read back: the cause is
/// often the jobs API itself, and a cleanup that failed silently would
/// be the same silence one level down.
async fn end_unhanded_run<F, Fut>(
    api_at: &F,
    left: Unhanded<'_>,
    cause: anyhow::Error,
) -> anyhow::Error
where
    F: Fn(reqwest::Method, String, Option<Value>) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
{
    end_unhanded_run_read(api_at, left, cause).await.0
}

/// [`end_unhanded_run`], with what read back beside the refusal — the
/// hook's outcome carries it (review 6cc2ab86 of car 97fac683).
async fn end_unhanded_run_read<F, Fut>(
    api_at: &F,
    left: Unhanded<'_>,
    cause: anyhow::Error,
) -> (anyhow::Error, CleanedUp)
where
    F: Fn(reqwest::Method, String, Option<Value>) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
{
    let run_short = &left.run_id[..8.min(left.run_id.len())];
    let packet_short = &left.packet[..8.min(left.packet.len())];
    let why = format!(
        "boss dispatch filed run {run_short} for `{}` and refused before any executor held its \
         prompt: {cause:#}",
        left.slug
    );
    let at = boss_clock_client::wall_now().to_rfc3339();
    let ended = end_run_refused(api_at, &left, &why, &at).await;
    let released =
        release_unhanded_claim(api_at, &left.claimed(), Some(left.run_id), &why, &at).await;
    let said = match (&ended, &released) {
        (Ok(()), Ok(Released::Done)) => format!(
            "nothing was handed over, and nothing is left half-open: run {run_short} is ENDED on \
             its `{REFUSED_SLUG}` terminal and `{}` on {packet_short} is RELEASED — ready, \
             nobody's, its run edge cleared — each read back (backlog f8bed383). No command \
             that finishes or releases this run by hand is owed; dispatch the packet again \
             {}",
            left.slug,
            match &left.held {
                Some(_) => "when there is room: the step says what it is held for",
                None => "once the cause is fixed",
            }
        ),
        _ => {
            let mut owed = Vec::new();
            match &ended {
                Ok(()) => owed.push(format!("run {run_short} is ENDED `{REFUSED_SLUG}`")),
                Err(e) => owed.push(format!(
                    "run {run_short} is NOT ended by this verb ({e}) — while it reads open, end \
                     it: boss step complete {} --step {REFUSED_SLUG}",
                    left.run_id
                )),
            }
            match &released {
                Ok(Released::Done) => {
                    owed.push(format!("`{}` on {packet_short} is RELEASED", left.slug))
                }
                // Not this dispatch's claim any more: another hand moved
                // it, and freeing it is not this verb's to do.
                Ok(Released::LeftAsFound(why)) => owed.push(format!(
                    "`{}` on {packet_short} is left as found ({why})",
                    left.slug
                )),
                Err(e) => owed.push(format!(
                    "`{}` on {packet_short} is NOT released ({e}) — release it: boss step \
                     release {packet_short} --step {} --why 'its run {run_short} was refused at \
                     dispatch'",
                    left.slug, left.slug
                )),
            }
            format!(
                "nothing was handed over, and ending what was filed did not all read back \
                 (backlog f8bed383): {}",
                owed.join("; ")
            )
        }
    };
    let cleaned = CleanedUp {
        ended: ended.is_ok(),
        released: matches!(released, Ok(Released::Done)),
    };
    (cause.context(said), cleaned)
}

/// The run's half: the reason on its packet, then its `refused`
/// terminal completed, read back.
async fn end_run_refused<F, Fut>(
    api_at: &F,
    left: &Unhanded<'_>,
    why: &str,
    at: &str,
) -> Result<(), String>
where
    F: Fn(reqwest::Method, String, Option<Value>) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
{
    let run_id = left.run_id;
    api_at(
        reqwest::Method::PATCH,
        format!("/api/jobs/{run_id}/metadata"),
        Some(json!({ ENDED_AT_DISPATCH_KEY: { "why": why, "by": left.by, "at": at } })),
    )
    .await
    .map_err(|e| format!("recording why failed: {e:#}"))?;
    let terminal = |run: &Value| {
        crate::envelope::steps(run)
            .into_iter()
            .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some(REFUSED_SLUG))
            .cloned()
    };
    let read = || async {
        api_at(reqwest::Method::GET, format!("/api/jobs/{run_id}"), None)
            .await
            .map_err(|e| format!("the run read failed: {e:#}"))?
            .ok_or_else(|| "the run read returned no body".to_string())
    };
    let run = read().await?;
    let step = terminal(&run).ok_or_else(|| format!("the run has no `{REFUSED_SLUG}` step"))?;
    let status = step.get("status").and_then(Value::as_str).unwrap_or("?");
    if !matches!(status, "pending" | "ready" | "active") {
        return Err(format!("its `{REFUSED_SLUG}` terminal is already {status}"));
    }
    let sid = step
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("its `{REFUSED_SLUG}` step has no id"))?;
    api_at(
        reqwest::Method::PUT,
        format!("/api/jobs/{run_id}/steps/{sid}"),
        Some(completed()),
    )
    .await
    .map_err(|e| format!("completing `{REFUSED_SLUG}` failed: {e:#}"))?;
    let after = read().await?;
    let done = terminal(&after)
        .is_some_and(|s| s.get("status").and_then(Value::as_str) == Some("completed"));
    let recorded = after
        .pointer(&format!("/metadata/{ENDED_AT_DISPATCH_KEY}/why"))
        .and_then(Value::as_str)
        == Some(why);
    match (done, recorded) {
        (true, true) => Ok(()),
        (false, _) => Err(format!(
            "the completion answered success and `{REFUSED_SLUG}` does not read back completed"
        )),
        (true, false) => Err(format!(
            "`{REFUSED_SLUG}` reads back completed, and the run does not hold \
             `{ENDED_AT_DISPATCH_KEY}` saying why"
        )),
    }
}

/// What the work step's half did: released it, or found it no longer
/// this dispatch's claim and left it as found (the reason why).
#[derive(Debug, PartialEq)]
enum Released {
    Done,
    LeftAsFound(String),
}

/// The work step's half: released the way `boss step release` releases
/// it (`crate::steps`), and only while it is still THIS dispatch's claim
/// — a step another hand moved since is left exactly as found.
async fn release_unhanded_claim<F, Fut>(
    api_at: &F,
    left: &Claimed<'_>,
    run: Option<&str>,
    why: &str,
    at: &str,
) -> Result<Released, String>
where
    F: Fn(reqwest::Method, String, Option<Value>) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
{
    let (packet, sid) = (left.packet, left.step_id);
    let read = || async {
        api_at(reqwest::Method::GET, format!("/api/jobs/{packet}"), None)
            .await
            .map_err(|e| format!("the packet read failed: {e:#}"))?
            .ok_or_else(|| "the packet read returned no body".to_string())
    };
    let find = |job: &Value| {
        crate::envelope::steps(job)
            .into_iter()
            .find(|s| s.get("id").and_then(Value::as_str) == Some(sid))
            .cloned()
            .ok_or_else(|| "the step is no longer on the packet".to_string())
    };
    let step = find(&read().await?)?;
    let status = step.get("status").and_then(Value::as_str).unwrap_or("?");
    let held_by = step.get("assignee_id").and_then(Value::as_str);
    let edge = step
        .pointer(&format!("/metadata/{}", boss_jobs::agent_runs::EDGE_KEY))
        .and_then(Value::as_str);
    if status != "active" {
        return Ok(Released::LeftAsFound(format!(
            "it is {status}, not the claim this dispatch made"
        )));
    }
    if let Some(h) = left.holder
        && held_by != Some(h)
    {
        return Ok(Released::LeftAsFound(format!(
            "it is held by {}, and the claim was {h}'s",
            held_by.unwrap_or("nobody")
        )));
    }
    // No run of this dispatch's: any edge names another's (883936f1).
    if let Some(other) = edge.filter(|r| Some(*r) != run) {
        return Ok(Released::LeftAsFound(format!(
            "it names run {other}, not this one"
        )));
    }
    let mut patch = crate::steps::release_patch(&step, why, Some(left.by), at);
    // In the SAME merge, so a refusal costs no write and no event of its
    // own (688 refusals in the week to 2026-12-01).
    if let Some(held) = left.held {
        patch[boss_jobs::held_for_resources::KEY] = held.clone();
    }
    // The run it came from, whether or not the edge was ever written —
    // and none named when the dispatch refused before filing one.
    if let Some(run) = run {
        patch[crate::steps::RELEASED_KEY][boss_jobs::step_release::FROM_RUN] = json!(run);
    }
    api_at(
        reqwest::Method::PATCH,
        format!("/api/jobs/{packet}/steps/{sid}/metadata"),
        Some(patch),
    )
    .await
    .map_err(|e| format!("clearing the edge failed: {e:#}"))?;
    api_at(
        reqwest::Method::PUT,
        format!("/api/jobs/{packet}/steps/{sid}"),
        Some(crate::steps::release_status()),
    )
    .await
    .map_err(|e| format!("handing it back failed: {e:#}"))?;
    crate::steps::confirm_released(&find(&read().await?)?, why)?;
    Ok(Released::Done)
}

/// Is this refused write the step race — the one refusal a status-only
/// completion answers by sending itself once more? Judged on the JSON
/// body the jobs API answered with (`crate::sor_client::api_at_signed` carries it
/// after the status), by `boss_jobs::step_metadata_write::is_step_race`:
/// the `code`, never the words, which are a person's (backlog 2aa2b19e,
/// review of car 24eb9471).
pub(crate) fn lost_the_step_race(e: &anyhow::Error) -> bool {
    let said = format!("{e:#}");
    said.find('{')
        .and_then(|at| {
            serde_json::Deserializer::from_str(&said[at..])
                .into_iter::<Value>()
                .next()?
                .ok()
        })
        .is_some_and(|body| boss_jobs::step_metadata_write::is_step_race(&body))
}

// ---------------------------------------------------------------------------
// The durable inbox — `boss dispatch --next [--station <tree station>]`
// ---------------------------------------------------------------------------
//
// WHY (design 8382bbb2, backlog 923b6571, decided 2026-09-19). Until
// this, a dispatch lived in the session that made it: `boss dispatch
// <packet>` printed a prompt and the session held the thread, so when
// the session died at ~15:39Z on 2026-09-19 fifteen `agent-run`
// packets were orphaned — twelve green but never handed back, three
// with a prompt printed and no executor ever started — and recovery
// was by hand.
//
// The fix is not a coordinator. The QUEUE already exists as data: a
// step declaring an `agent` block under a role projects an
// `a.<role>.<model-slug>` station (`station_projection::agent_stations`),
// and the packet sits in it while the step is ready. What was missing
// was the door OUT of it — this verb, which asks the record what is
// waiting and takes the first piece of it. Nothing is handed from the
// process that filed the work to the one that runs it; the record is
// the whole hand-off, which is what makes the work outlive either.
//
// A ROLE OR A MODEL IS AN EXECUTOR FILTER, NOT A STATION (design
// 6e42c6de car 1, backlog d49e5ddb, David 2026-11-10). The station this
// verb read was NAMED, and the name every drain used was a GENERATED
// one, `a.<role>.<model-slug>`: a view of everything a role on a model
// could do, standing outside the tree with no parent, capacity or
// allocation — 724 packets at 07:30Z that day, the yard's second
// largest pile and no place work flows through. Who may execute a step
// is checked at the claim; where work stands is the tree. So the verb
// pulls from the executor's own TREE station and its subtree — the
// seats its agents row declares, in the order it serves them (design
// 506e0a1c), else the company, the root — and filters what it walks by
// what that executor may claim ([`Executor`]). `--station` still
// narrows the pull to one declared tree station. A generated `q.`/`a.`
// name is REFUSED, naming this form ([`generated_station_refusal`]), so
// a drain prompt or an agent memory still spelling one is corrected
// rather than answered from a view the design retires.
//
// Nothing is guessed from the row's `role`: the roles the filter reads
// are the ones the server's `for=me` answer names for the caller (design
// ea906603 Q2), the vocabulary a step's `authority_role` is spelled in.

/// The generated station families design 6e42c6de retires: `q.<role>.<kind>`
/// (`boss_jobs::station_projection::station_name`) and `a.<role>.<model>`
/// (`agent_station_name`). The authored `q.platform-admin.task` row is
/// one of them by name and by purpose — the role filter over the company
/// — so it is refused with them (design 2910ec3d's handoff: car 1 targets
/// the root for that queue).
const GENERATED_STATION_PREFIXES: [&str; 2] = ["q.", "a."];

/// The refusal for a generated station name, naming the form that
/// replaces it; `None` for any other name.
pub(crate) fn generated_station_refusal(name: &str) -> Option<String> {
    GENERATED_STATION_PREFIXES
        .iter()
        .any(|prefix| name.starts_with(prefix))
        .then(|| {
            format!(
                "`{name}` is a generated role/model station, and a role or a model is an \
                 executor filter, not a station (design 6e42c6de) — nothing claimed, nothing \
                 filed. Run `boss dispatch --next`: it pulls from your own tree station and its \
                 subtree (the seats your agents row declares, else the root of the station \
                 tree), taking only steps your role, model and assignment let you claim. `boss \
                 dispatch --next --station <tree station>` narrows that to one declared station \
                 (`boss-api GET /api/stations` lists them: a tree station has an `id`)."
            )
        })
}

/// Who is pulling, as `--next` filters for it (design 6e42c6de): the ids
/// and roles the server's `for=me` answer names for the caller, the
/// model its agents row runs (`default_model`), and the model CLASS that
/// row records (`model_class`, T2d 06d8988b). `None` is a caller no
/// agents row names: like the claim door's model half
/// (`StationCapability::allows_model`), it runs no model and is filtered
/// on none where the step's version declares no executor kind.
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg(test)]
pub(crate) struct Executor {
    pub ids: Vec<String>,
    pub roles: Vec<String>,
    pub model: Option<String>,
    pub model_class: Option<String>,
}

/// What the packet's PINNED version declares of a step's executor, as
/// [`demand_in_row`] reads it: `Ok(None)` declares no kind, `Err` a
/// declaration the claim door admits nobody on.
#[cfg(test)]
pub(crate) type Demand = Result<Option<boss_jobs::step_executor::ExecutorDemand>, String>;

/// The executor kind `pinned` — the packet's pinned version row, as
/// `GET /api/workflows/{kind}/versions/{v}` serves it — declares for
/// `step` (by its `spec_slug`, the row's step `title`): the declaration
/// `boss_jobs::step_executor::demanded_by` reads for the claim door, read
/// here off the served JSON the way [`block_in_row`] reads the agent
/// block, through the one parser. No row in hand, no such step, or no
/// `executor` declares nothing.
#[cfg(test)]
pub(crate) fn demand_in_row(step: &Value, pinned: Option<&Value>) -> Demand {
    let (Some(slug), Some(row)) = (step.get("spec_slug").and_then(Value::as_str), pinned) else {
        return Ok(None);
    };
    let declared = row
        .get("steps")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|s| s.get("title").and_then(Value::as_str) == Some(slug))
        .and_then(|s| s.get("executor"))
        .and_then(Value::as_str);
    match declared {
        Some(declared) => boss_jobs::step_executor::ExecutorDemand::parse(declared),
        None => Ok(None),
    }
}

#[cfg(test)]
impl Executor {
    /// Why this executor may NOT claim `step`, whose agent settings are
    /// `settings` and whose pinned version declares `demand`; `None` when
    /// it may. The role half asks only of a step nobody holds: one handed
    /// to the executor is claimed by the one it names whatever its role,
    /// the claim door's own first rule
    /// (`claimant_holds_authority_with_native`).
    ///
    /// THE EXECUTOR HALF IS THE CLAIM DOOR'S (backlog e1eaf72b, folding
    /// d211259c). Where the pinned version declares an executor kind, the
    /// door admits a holder through `step_executor::judge_holder` — for
    /// `model:<class>` a robot whose agents row records that class — and
    /// so does this filter, over what the walk read. It used to compare
    /// the block's `agent_model`, the model a run LAUNCHES on, with the
    /// executor's `default_model`: measured 2026-11-11 22:45Z, agent-codex
    /// (`gpt-6.1-sol`, class `sol`) was refused every v21 build step
    /// (`executor = "model:opus|sol"`, `agent_model = opus-5-5`) and told
    /// nothing was claimable. A version that declares no kind keeps that
    /// launch-model comparison, the rule it was admitted under.
    pub(crate) fn refusal(
        &self,
        step: &Value,
        settings: &Settings,
        demand: &Demand,
    ) -> Option<String> {
        boss_jobs::station_claim::PullExecutor {
            ids: self.ids.clone(),
            roles: self.roles.clone(),
            model: self.model.clone(),
            model_class: self.model_class.clone(),
        }
        .refusal(
            step.get("metadata").unwrap_or(&Value::Null),
            step.get("assignee_id").and_then(Value::as_str),
            &settings.model,
            demand,
        )
    }

    /// Whether `step` declares an agent block (through [`settings_for`])
    /// that this executor may claim under its pinned version `pinned`.
    fn takes(&self, step: &Value, row: Option<&Value>, pinned: Option<&Value>) -> bool {
        settings_for(step, row).is_some_and(|settings| {
            self.refusal(step, &settings, &demand_in_row(step, pinned))
                .is_none()
        })
    }
}

/// The step `--next` takes from a packet: the first READY step held by
/// nobody or nominated to the caller, declaring an agent block — through
/// [`settings_for`], the packet's projection else `row`'s step (the
/// kind's ACTIVE row), the fact backlog 51aef4dd resolved queue
/// membership on, so the verb selects on what the queue does rather than
/// a second opinion about it (selecting on the projection alone read a
/// queue of 47 pinned page-audit packets and took none of them) — and
/// one `who` may claim ([`Executor::refusal`]) under the packet's pinned
/// version `pinned`.
///
/// ONE PASS, AND NO NAME JUMPS THE QUEUE (backlog e1eaf72b). The walk
/// took the caller's own nominations first (67d4344b), because the
/// dispatcher named nearly every ready step to one agent; that
/// matchmaker is retired, so work stands at its station and is taken in
/// the station's order. A standing nomination of the caller's is still
/// its own to take where it stands — the claim door admits a re-claim
/// by the holder — and one held by another is not raced for.
///
/// ACTIVE steps are deliberately not candidates although the station
/// holds them (a queue shows what is being worked as well as what is
/// waiting): they are somebody's, and the claim would 409.
#[cfg(test)]
pub(crate) fn waiting_step<'a>(
    job: &'a Value,
    row: Option<&Value>,
    pinned: Option<&Value>,
    who: &'a Executor,
) -> Option<&'a Value> {
    open_takeable(job, &who.ids).find(|s| who.takes(s, row, pinned))
}

/// Ready steps held by nobody or nominated to one of `me` — the
/// candidates [`waiting_step`] judges.
#[cfg(test)]
fn open_takeable<'a>(job: &'a Value, me: &'a [String]) -> impl Iterator<Item = &'a Value> {
    crate::envelope::steps(job).into_iter().filter(move |s| {
        s.get("status").and_then(Value::as_str) == Some("ready")
            && s.get("assignee_id")
                .and_then(Value::as_str)
                .is_none_or(|holder| me.iter().any(|m| m == holder))
    })
}

/// Native selection provenance copied onto the run as `selected_by.next`.
/// `receipt_json` is the original server artifact, including the claim;
/// filing that run never claims the source a second time. Historical
/// runs retain their earlier walk-shaped provenance unchanged.
#[derive(Debug, Clone)]
pub(crate) struct Pulled {
    /// `{ station, position, of, pass, skipped }` — see [`next_at`].
    pub walk: Value,
    /// The id the agents registry ties to the pulling actor, which the
    /// claim door records as the claimant in place of an alias (backlog
    /// 9bd65d7c). `None` for an actor no single row names.
    pub registered: Option<String>,
}

impl Pulled {
    fn planned_run_id(&self) -> Result<Option<String>> {
        if self.walk.get("receipt_json").is_none() {
            return Ok(None);
        }
        self.walk
            .get("run_id")
            .map(|value| {
                let value = value
                    .as_str()
                    .context("native planned run id must be a string")?;
                uuid::Uuid::parse_str(value).context("native planned run id must be a UUID")?;
                Ok(value.to_owned())
            })
            .transpose()
    }

    fn native_claim(&self, actor: &str) -> Result<Option<Value>> {
        let Some(original) = self.walk.get("receipt_json") else {
            return Ok(None);
        };
        let original = original
            .as_str()
            .context("native selection original must be a JSON string")?;
        let receipt = boss_jobs::station_claim::SelectionReceipt::from_json(original.to_owned())?;
        let claim = &receipt["claimed_step"];
        let mine = |found: &Value| {
            crate::station_pull::names_puller(found.as_str(), actor, self.registered.as_deref())
        };
        if !mine(&receipt["actor"])
            || !mine(&claim["assignee_id"])
            || claim["status"] != "active"
            || claim["job_id"] != receipt["selected"]["job_id"]
            || claim["id"] != receipt["selected"]["step_id"]
            || ["job_id", "id", "spec_slug"].iter().any(|key| {
                claim[*key]
                    .as_str()
                    .is_none_or(|value| value.trim().is_empty())
            })
        {
            bail!("native selection original does not identify this actor's selected active claim");
        }
        Ok(Some(claim.clone()))
    }
}

/// The run's [`boss_jobs::agent_runs::SELECTED_BY_KEY`]: the walk when
/// the queue chose the packet, else the packet the caller named (the id
/// its reference resolved to). Every run carries one or the other, so
/// a queue-order fault can be told from an operator's choice off the
/// run itself (backlog c9dd306a).
pub(crate) fn selected_by(pulled: Option<&Pulled>, packet: &str) -> Value {
    match pulled {
        Some(p) => json!({ "next": p.walk }),
        None => json!({ "named": packet }),
    }
}

/// `boss dispatch --next [--station <named>]` at `base`: resolve who is
/// pulling ([`Executor`]) and the tree stations it pulls from, then take
/// the first of them whose native door claims a step ([`native_pull_from`]).
/// `Ok(None)` is an empty inbox — a runner asking again in a minute is
/// the normal case, not an error.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn next_at(
    http: &crate::machine_http::MachineClient,
    base: &str,
    repo: &Path,
    named: Option<&str>,
    over: &Overrides,
    actor: &str,
    owner: &str,
    host: &str,
) -> Result<Option<Dispatched>> {
    use reqwest::Method;

    // Refused before any read: the name is the defect, not the record.
    if let Some(why) = named.and_then(generated_station_refusal) {
        bail!("boss dispatch --next: {why}");
    }

    let api_at = |method: Method, path: String| {
        let signature = crate::identity::Signature::As(actor.to_string());
        async move { crate::sor_client::api_at_signed(http, base, method, &path, None, signature).await }
    };

    // The registry supplies the ordered seats. Selection and executor
    // admissibility belong to the native claim door, under its owners.
    let agents = crate::dispatch_launch::agents_at(http, base, actor)
        .await
        .context("reading the agents registry for the model and the seats of the executor")?;
    // The id the claim door records this actor as — an alias signs, its
    // registered id holds (backlog 9bd65d7c).
    let registered = resolve_agent(&agents, actor);
    let row = registered.as_deref().and_then(|id| {
        agents
            .iter()
            .find(|a| a.get("id").and_then(Value::as_str) == Some(id))
    });
    let seats: Vec<String> = row
        .and_then(|r| r.get("stations"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();

    // WHERE. The tree as the registry serves it — a tree station has an
    // `id`; a projected one has none — read whole, because a name absent
    // from part of a list is not absent.
    let registry = api_at(Method::GET, "/api/stations".to_string())
        .await
        .context("reading the station registry for the station tree")?;
    let total = registry
        .as_ref()
        .and_then(|b| b.get("total"))
        .and_then(Value::as_u64);
    let stations = crate::train::rows(registry)?;
    if total.is_some_and(|t| t != stations.len() as u64) {
        bail!(
            "boss dispatch --next: the station registry answered {} of {total:?} rows, and a \
             tree cannot be read from part of it",
            stations.len()
        );
    }
    let tree = station_tree_of(&stations);
    let root = match tree
        .iter()
        .filter(|(_, parent)| parent.is_none())
        .collect::<Vec<_>>()
        .as_slice()
    {
        [(name, _)] => name.to_string(),
        roots => bail!(
            "boss dispatch --next: the station tree has {} roots, and the company is the one \
             root — nothing claimed, nothing filed",
            roots.len()
        ),
    };
    let declared = |name: &str| -> Result<()> {
        if let Some(why) = generated_station_refusal(name) {
            bail!("boss dispatch --next: {why}");
        }
        if !tree.iter().any(|(n, _)| *n == name) {
            bail!(
                "boss dispatch --next: `{name}` is not a declared station of the tree (no \
                 active row of that name carries an `id`) — nothing claimed, nothing filed"
            );
        }
        Ok(())
    };
    let pending_station = crate::station_pull::Journal::open(base, actor)?
        .pending_station()
        .map(str::to_owned);
    if let (Some(named), Some(pending)) = (named, pending_station.as_deref())
        && named != pending
    {
        bail!("a pending native pull at {pending} must be reconciled before pulling {named}");
    }
    let pull: Vec<String> = match (named, pending_station) {
        (_, Some(pending)) => vec![pending],
        (Some(name), None) => {
            declared(name)?;
            vec![name.to_string()]
        }
        // Seated nowhere, the executor stands at the company.
        (None, None) if seats.is_empty() => vec![root.clone()],
        (None, None) => {
            for seat in &seats {
                declared(seat)
                    .with_context(|| format!("{actor}'s agents row seats it at {seat}"))?;
            }
            let mut stations = seats;
            if !stations.contains(&root) {
                stations.push(root.clone());
            }
            stations
        }
    };

    // Declined at one station, passed over at every station this pull
    // asks next (backlog 96d3dd84).
    let mut declined = std::collections::BTreeSet::new();
    for station in &pull {
        if let Some(dispatched) = native_pull_from(
            http,
            base,
            repo,
            station,
            over,
            actor,
            registered.as_deref(),
            owner,
            host,
            &mut declined,
        )
        .await?
        {
            return Ok(Some(dispatched));
        }
    }
    Ok(None)
}

/// One station's native pull: claim its head, dispatch it, and hand the
/// claim back on a refusal.
///
/// A PACKET A CAR ALREADY CARRIES IS DECLINED, AND THE PULL ASKS AGAIN
/// (backlog 96d3dd84). The station's order cannot see the car doors —
/// they read the item's cars, their review runs and the forge — so the
/// head may be a packet [`dispatch_to`] refuses as ALREADY A CAR or
/// ALREADY ON MAIN ([`CarriedByACar`]). Until 2026-11-27 that refusal
/// ended the pull with the claim handed back, and the next pull was
/// handed the same head: item 78576624 at least five times running, so
/// the seat pulled nothing at all. Now, once the attempt is observed
/// ended ([`crate::station_pull::attempt_ended_at`]), the packet joins
/// `declined` and a fresh request asks the station again with it passed
/// over, so the door that refuses and the pull that offers judge by ONE
/// predicate — the door's own — and can never disagree. Every other
/// refusal still ends the pull as before. `declined` is the caller's, so
/// a packet declined at a seat is passed over at the root too; it is
/// bounded by the server's own [`boss_jobs::station_claim::MAX_DECLINED`],
/// and a packet offered again after it was declined stops the pull.
#[allow(clippy::too_many_arguments)]
async fn native_pull_from(
    http: &crate::machine_http::MachineClient,
    base: &str,
    repo: &Path,
    station: &str,
    over: &Overrides,
    actor: &str,
    registered: Option<&str>,
    owner: &str,
    host: &str,
    declined: &mut std::collections::BTreeSet<String>,
) -> Result<Option<Dispatched>> {
    let mut journal = crate::station_pull::Journal::open(base, actor)?;
    loop {
        let pending = journal.request(station)?;
        let request_id = pending.request_id;
        eprintln!("boss station pull: {actor} at {station}, request {request_id}");
        let answer = match crate::station_pull::claim_next_declining_at(
            http, base, station, actor, registered, request_id, declined,
        )
        .await
        {
            Ok(answer) => answer,
            Err(cause) => {
                if let Some(refusal) = cause.downcast_ref::<crate::station_pull::RecordedRefusal>()
                {
                    return match journal.refused(refusal) {
                        Ok(()) => Err(cause),
                        Err(retention) => Err(cause.context(format!(
                            "could not retain the original refusal; pending request kept: {retention:#}"
                        ))),
                    };
                }
                // REQUEST ca07ee84, REPLAYED FOR TWO DAYS (backlog 614c2bb7).
                // An answered refusal says this send committed nothing; whether
                // an earlier, answer-lost send did is the receipt door's to
                // say, read as its own request. Only its 404 ends the request,
                // and the next pull opens a fresh one; a recorded original or
                // an unreadable door keeps it to be replayed.
                if cause
                    .downcast_ref::<crate::station_pull::AnsweredRefusal>()
                    .is_some()
                {
                    use crate::station_pull::ReceiptRead;
                    return Err(
                        match crate::station_pull::receipt_at(
                            http, base, actor, registered, request_id,
                        )
                        .await
                        {
                            Ok(ReceiptRead::None) => match journal.unclaimed() {
                                Ok(()) => cause.context(format!(
                                    "request {request_id} ended: the server holds no receipt for \
                                     it, so nothing was claimed; the next pull opens a fresh request"
                                )),
                                Err(retention) => cause.context(format!("{retention:#}")),
                            },
                            Ok(ReceiptRead::Recorded) => cause.context(format!(
                                "the server holds a receipt for request {request_id}; the next \
                                 pull replays it"
                            )),
                            Err(door) => cause.context(format!(
                                "the receipt door could not say whether request {request_id} \
                                 committed; pending request kept: {door:#}"
                            )),
                        },
                    );
                }
                return Err(cause);
            }
        };
        let Some(receipt) = answer else {
            journal.empty()?;
            return Ok(None);
        };
        journal.remember(receipt.json())?;
        let pulled = Pulled {
            walk: json!({
            "station":station, "method":"native claim-next", "receipt_json":receipt.json(), "run_id":pending.run_id,
            }),
            registered: registered.map(str::to_owned),
        };
        let claim = pulled
            .native_claim(actor)?
            .context("native pull returned no claimed step")?;
        let packet = claim["job_id"]
            .as_str()
            .context("native claim has no packet")?
            .to_string();
        let slug = claim["spec_slug"]
            .as_str()
            .context("native claim has no step slug")?;
        let dispatched = dispatch_to(
            http,
            base,
            repo,
            &packet,
            Some(slug),
            Some(&pulled),
            over,
            false,
            None,
            actor,
            owner,
            host,
            BriefSource::Rendered,
            None,
        )
        .await;
        let cause = match dispatched {
            Ok(dispatched) => {
                journal.handed()?;
                return Ok(Some(dispatched));
            }
            Err(cause) => cause,
        };
        match crate::station_pull::attempt_ended_at(http, base, actor, &pending, &receipt).await {
            Ok(true) => journal.handed()?,
            Ok(false) => return Err(cause),
            Err(observation) => {
                return Err(cause.context(format!(
                    "pull reconciliation unavailable; pending request retained: {observation:#}"
                )));
            }
        }
        let carried = cause
            .downcast_ref::<CarriedByACar>()
            .is_some_and(|refused| refused.packet == packet);
        if !carried {
            return Err(cause.context(
                "the previous attempt has ended; its transport journal was cleared; no new work was pulled",
            ));
        }
        let short = &packet[..packet.len().min(8)];
        if declined.contains(&packet) {
            return Err(cause.context(format!(
                "{station} offered {short} again after this pull declined it, so the server did \
                 not pass over it: no new work was pulled (96d3dd84)"
            )));
        }
        if declined.len() >= boss_jobs::station_claim::MAX_DECLINED {
            return Err(cause.context(format!(
                "this pull has declined {} packets already carried by a car, its bound: no new \
                 work was pulled (96d3dd84)",
                declined.len()
            )));
        }
        eprintln!(
            "boss station pull: {short} is declined for the rest of this pull, and {station} is \
             asked again — its dispatch door refused it and the claim is handed back (96d3dd84):\n  \
             {cause:#}"
        );
        declined.insert(packet);
    }
}

/// The tree rows of a station registry answer, as `(name, parent)`: a
/// row carrying an `id` stands in the tree; a projected row has none.
fn station_tree_of(stations: &[Value]) -> Vec<(&str, Option<&str>)> {
    stations
        .iter()
        .filter(|s| s.get("id").and_then(Value::as_str).is_some())
        .filter_map(|s| {
            let name = s.get("name").and_then(Value::as_str)?;
            Some((name, s.get("parent").and_then(Value::as_str)))
        })
        .collect()
}

/// `boss dispatch --next [--station <tree station>]` at the resolved base.
pub async fn next(
    station: Option<String>,
    model: Option<String>,
    budget: Option<f64>,
    effort: Option<String>,
) -> Result<()> {
    // Both native pull verbs must have somewhere to send the prompt
    // before the station acquires a step or starts a local pull journal.
    if let Some(why) = discarded_stdout_refusal() {
        bail!("{why}");
    }
    let base = crate::sor_client::resolve_jobs_base(None)?;
    let repo = crate::brief::repo_root()?;
    let actor = crate::identity::sign(&reqwest::Method::POST, "/api/jobs")?;
    let owner = crate::owner::for_filing_at(&base).await;
    let host = crate::prove::host();
    let over = Overrides {
        model,
        budget_usd: budget,
        effort,
        ..Overrides::default()
    };
    if let Some(b) = over.budget_usd
        && !(b.is_finite() && b > 0.0)
    {
        bail!("--budget must be a positive number of dollars, got {b}");
    }
    next_at(
        &crate::sor_client::machine_client()?,
        &base,
        &repo,
        station.as_deref(),
        &over,
        &actor,
        &owner,
        &host,
    )
    .await?;
    Ok(())
}

/// The step `--report` completes.
pub(crate) const REPORTED_SLUG: &str = "reported";

/// What a run spent, in the two shapes a reporter can be in — the
/// same two `boss_jobs::agent_runs::TokenUsage` records, parsed from
/// `--tokens N` (a total) or `--tokens IN,OUT` (a split, priceable).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tokens {
    Total(u64),
    Split {
        input: u64,
        output: u64,
    },
    /// The four counts read from the run's transcript — never typed
    /// (backlog e6b2066f; [`crate::transcript_usage`]).
    Metered {
        input: u64,
        cache_write: u64,
        cache_read: u64,
        output: u64,
    },
}

impl Tokens {
    pub(crate) fn total(self) -> u64 {
        match self {
            Tokens::Total(t) => t,
            Tokens::Split { input, output } => input.saturating_add(output),
            Tokens::Metered {
                input,
                cache_write,
                cache_read,
                output,
            } => input
                .saturating_add(cache_write)
                .saturating_add(cache_read)
                .saturating_add(output),
        }
    }

    /// The record's own shape for this count — one mapping, so the
    /// basis a line prints is the one the record derives.
    pub(crate) fn usage(self) -> TokenUsage {
        match self {
            Tokens::Total(total) => TokenUsage::TotalOnly { total },
            Tokens::Split { input, output } => TokenUsage::Split { input, output },
            Tokens::Metered {
                input,
                cache_write,
                cache_read,
                output,
            } => TokenUsage::Metered {
                input,
                cache_write,
                cache_read,
                output,
            },
        }
    }
}

/// `--tokens` as typed: digits, or two digit runs joined by a comma.
pub(crate) fn parse_tokens(s: &str) -> std::result::Result<Tokens, String> {
    let bad = || {
        format!(
            "--tokens {s:?} is not a count: give a total (--tokens 761000) or the split the \
             usage line shows (--tokens 740000,21000 as input,output) — a split is priced at \
             the card's two rates, a total at the model's declared blend"
        )
    };
    let n = |t: &str| t.trim().replace('_', "").parse::<u64>().map_err(|_| bad());
    match s.split_once(',') {
        Some((i, o)) => Ok(Tokens::Split {
            input: n(i)?,
            output: n(o)?,
        }),
        None => Ok(Tokens::Total(n(s)?)),
    }
}

/// The builder's handback as `--report` takes it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Report {
    pub summary: String,
    pub spend_usd: Option<f64>,
    /// The count the caller TYPED (`--tokens`), when it typed one.
    pub tokens: Option<Tokens>,
    /// The run's transcript, read (backlog e6b2066f). When present it
    /// is the count the record carries ([`Report::counted`]) and the
    /// typed one rides `detail` beside it for comparison.
    pub meter: Option<crate::transcript_usage::Metered>,
}

impl Report {
    /// The count the record carries: the transcript's four counts when
    /// the run was metered, else what the caller typed.
    pub(crate) fn counted(&self) -> Option<Tokens> {
        match &self.meter {
            Some(m) => Some(Tokens::Metered {
                input: m.usage.input,
                cache_write: m.usage.cache_write,
                cache_read: m.usage.cache_read,
                output: m.usage.output,
            }),
            None => self.tokens,
        }
    }
}

/// The merging PATCH the report writes onto the run packet: the keys
/// the agent-run schema names for the report (`spend_usd`, `tokens`,
/// numbers) and the summary as `report` — so the handback is on the
/// record the moment it arrives, whether or not `reported` has opened.
pub(crate) fn report_patch(r: &Report) -> Value {
    let mut md = serde_json::Map::new();
    md.insert("report".into(), json!(r.summary));
    if let Some(d) = r.spend_usd {
        md.insert("spend_usd".into(), json!(d));
    }
    if let Some(t) = r.counted() {
        md.insert("tokens".into(), json!(t.total()));
    }
    Value::Object(md)
}

/// The run packet key the report writes [`model_observed`] under.
pub(crate) const MODEL_OBSERVED_KEY: &str = boss_jobs::car_release::MODEL_OBSERVED_KEY;

/// The declared model and the observed one, as two facts and a sentence.
/// `observed` is what the metered transcript's billed turns name, and
/// `null` when the run was not metered or its transcript names none —
/// it has no other source, so a declaration can never arrive in it.
pub(crate) fn model_observed(run: &Value, r: &Report) -> Value {
    let declared = run
        .pointer("/metadata/model")
        .and_then(Value::as_str)
        .unwrap_or("nothing");
    let observed = r.meter.as_ref().and_then(|m| m.models.recorded());
    let why = match &r.meter {
        None => "the run was not metered: no transcript was read",
        Some(_) => "its transcript names no model on a billed turn of this run",
    };
    json!({
        "declared": declared,
        "observed": observed,
        "says": crate::dispatch_launch::model_line(declared, observed.as_deref(), Some(why)),
    })
}

/// The `reported` completion's fields, for the step merge door: the
/// step's three declared fields (`summary` required; `spend_usd` and
/// `tokens` are string fields on the row) and nothing else — the door
/// keeps what the step already holds (two writes, as [`briefed_writes`]
/// says why).
pub(crate) fn reported_writes(r: &Report) -> Value {
    let mut md = serde_json::Map::new();
    md.insert("summary".into(), json!(r.summary));
    if let Some(d) = r.spend_usd {
        md.insert("spend_usd".into(), json!(d.to_string()));
    }
    if let Some(t) = r.counted() {
        md.insert("tokens".into(), json!(t.total().to_string()));
    }
    Value::Object(md)
}

/// The registered id the run's `agent` signs as, off `GET /api/agents`:
/// the id itself when it already is one, else the row whose aliases
/// hold the login. `None` is "no row names it" — the record cannot
/// name its CPU, and the refusal says how to register one.
pub(crate) fn resolve_agent(agents: &[Value], login: &str) -> Option<String> {
    let id_of = |a: &Value| a.get("id").and_then(Value::as_str).map(str::to_string);
    // EXACTLY ONE (review f7f0b689, N3). This took the first row an alias
    // matched, so one alias on two rows resolved to whichever sorted
    // first and a run's Building was placed with it. Two rows naming one
    // login name nobody; `--started` already demanded one.
    let mut named = agents.iter().filter(|a| {
        id_of(a).as_deref() == Some(login)
            || a.get("aliases")
                .and_then(Value::as_array)
                .is_some_and(|al| al.iter().any(|x| x.as_str() == Some(login)))
    });
    let first = named.next()?;
    match named.next() {
        Some(_) => None,
        None => id_of(first),
    }
}

/// The claim door's 409, read back off the error it became: the holder
/// it named and the status it found (`boss_jobs::active_holder`'s body,
/// which the signed door quotes after `-> 409 Conflict: `). Nothing for
/// any other failure, or a 409 that names no holder.
pub(crate) fn claim_refusal(err: &anyhow::Error) -> Option<(String, String)> {
    const MARK: &str = "-> 409 Conflict: ";
    err.chain().find_map(|cause| {
        let text = cause.to_string();
        let (_, rest) = text.split_once(MARK)?;
        // The body is the first JSON value; the door may print its ways
        // out on the lines after it.
        let body: Value = serde_json::Deserializer::from_str(rest)
            .into_iter::<Value>()
            .next()?
            .ok()?;
        let field = |k: &str| body.get(k).and_then(Value::as_str).map(str::to_string);
        Some((field("holder")?, field("status")?))
    })
}

/// Whether the 409's `holder` is the caller: the spelling it signs as,
/// or — through the agents registry — the same registered agent in its
/// other spelling. The claim door stores an agent's registered id for
/// its own claimant, so a coordinator signing as its login holds the
/// step as its id (backlog 5487223c).
pub(crate) fn holder_is_caller(holder: &str, caller: &str, agents: &[Value]) -> bool {
    holder == caller
        || resolve_agent(agents, caller).is_some_and(|me| Some(me) == resolve_agent(agents, holder))
}

/// The hand-over a claim refused on the caller's OWN active hold needs
/// (backlog 5487223c, part 1). A claim takes only a READY step, so a
/// step the caller already claimed — then dispatched, or launched for
/// another harness — must be released first; until this, only a code
/// comment said so.
///
/// THE RUN ON THE STEP IS NAMED BEFORE THE RELEASE (backlog f80d8024,
/// review 96d0f631). A plain `boss dispatch` claims the step AND writes
/// its run's id on it as `agent_run`, so that is the usual way a caller
/// comes to hold one ACTIVE. Releasing clears the edge and leaves the
/// run open until a silence rule settles it, and if its agent is still
/// working the next dispatch puts two executors on one step — which is
/// why `boss step release` says to read the run first. `run` is that
/// edge, off the step the dispatch already read; nothing is fetched.
fn release_first(packet: &str, slug: &str, holder: &str, run: Option<&str>) -> String {
    let release = format!(
        "{}, then dispatch it again",
        step_release_command(packet, slug)
    );
    match run {
        Some(run) => {
            // The read names the FULL id; the short form is for reading
            // (backlog 0a76509e). `boss job get` resolves a short id only
            // among the newest open packets, so an old run — exactly the
            // stale case where a release is right — answered no match.
            let short = run.get(..8).unwrap_or(run);
            format!(
                "`{slug}` on {packet} is ACTIVE and held by you ({holder}), and run {short} is on \
                 it — read it first: boss job get {run}. A release clears that edge and leaves \
                 the run open, and while its agent still works a second dispatch puts two \
                 executors on one step. Only once that run is finished or dead, hand the step \
                 back: {release}"
            )
        }
        None => format!(
            "`{slug}` on {packet} is ACTIVE and held by you ({holder}) — a claim takes only a \
             ready step, so hand it back first: {release}"
        ),
    }
}

fn step_release_command(packet: &str, slug: &str) -> String {
    format!("boss step release {packet} --step {slug} --why '<why it is handed on>'")
}

/// The step whose `result` says which terminal the run reached.
pub(crate) const BUILDING_SLUG: &str = boss_jobs::car_release::BUILDING_SLUG;

/// The run's outcome, READ from the terminal it reached rather than
/// asserted (backlog 8f1de7bf, 2026-09-19: `run_record` hardcoded
/// `"success"`, so a run that refused was recorded identically to one
/// that landed green first try — all 24 rows in the live table said
/// success). The `result` field on `building` is required and
/// enum-checked by the Workflow row, so the four values below are the
/// whole fork: `gated` is the gate's green, `delivered` is a run that
/// ships no car finishing its work (backlog a9c6ed5b — an analyst has
/// no gate to go green, and a success recorded as anything else is a
/// packet asserting something untrue of the run), `refused` is an
/// agent that stopped without doing it, `died` is the silence rule's
/// verdict — and silence is refused exactly like failure. A value the
/// protocol admits and this match does not reads as "no terminal
/// reached", which would drop the run's spend from `agent_runs`
/// entirely; `every_value_the_protocol_admits_is_an_outcome_this_records`
/// holds the two equal (CLAUDE.md 9a).
///
/// `None` is "the run has reached no terminal yet", which is not an
/// outcome: the report can arrive before the green, and the row is
/// insert-once, so a guess made here would be the permanent record.
///
/// THE TERMINAL IS READ FIRST (design da8b2b9d, backlog c1d9eacf,
/// 2026-11-25). A run ended at dispatch — `end_run_refused`, before
/// any executor held its prompt — completes its `refused` terminal,
/// and that aborted outcome SKIPS `building`, so `building` carries no
/// `result` and this read `None` of a run already closed (live run
/// 1d4a6d9f, 2026-11-24). A skipped step is not reopened to carry a
/// field: the terminal is the record, so `landed` and `unreported`
/// are success, `refused` is cancelled and `died` is failed, and
/// `building`'s `result` is read only on a run with no terminal yet —
/// the window between a report and its green. Such a run spent
/// nothing and still gets no `agent_runs` row: nothing posts one at
/// dispatch, and a report on it is the only writer.
/// `every_value_the_protocol_admits_is_an_outcome_this_records` holds
/// every declared terminal to this match (CLAUDE.md 9a).
pub(crate) fn run_outcome(run: &Value) -> Option<&'static str> {
    if let Some(terminal) = run_terminal(run) {
        return match terminal {
            "landed" | "unreported" | EVIDENCE_TERMINAL => Some("success"),
            "refused" => Some("cancelled"),
            "died" => Some("failed"),
            _ => None,
        };
    }
    // `evidence-only` is the building result that routes to
    // EVIDENCE_TERMINAL (backlog 7fece209, gate 4e3b36a1): read in the
    // window before that terminal completes, it is the same success the
    // terminal arm above records, as an analyst's `delivered` is.
    match building_result(run)? {
        "gated" | "delivered" | EVIDENCE_RESULT => Some("success"),
        "refused" => Some("cancelled"),
        "died" => Some("failed"),
        _ => None,
    }
}

pub(crate) use boss_jobs::agent_runs::evidence_only::{EVIDENCE_RESULT, EVIDENCE_TERMINAL};

/// The terminal a run reached: the slug of its completed `outcome`
/// step, or `None` while it has reached none (design da8b2b9d). Read
/// off the step's own kind, so a task step never passes for one.
pub(crate) fn run_terminal(run: &Value) -> Option<&str> {
    crate::envelope::steps(run).into_iter().find_map(|s| {
        let field = |k: &str| s.get(k).and_then(Value::as_str);
        (field("kind") == Some("outcome") && field("status") == Some("completed"))
            .then(|| field("spec_slug"))
            .flatten()
    })
}

/// What `--report` tells a run that has reached no terminal — and the
/// command that ends it (backlog 2e4d7624, 2026-09-22).
///
/// The refusal was already correct about the CONDITION and said
/// nothing about what to do: "once the run has landed, refused or
/// died" is a state with no verb attached, and the verb was not
/// discoverable — the builder who hit it on run 93bcd09c found it by
/// reading `infra/platform/workflows/agent-run.toml`. The cost of not
/// naming it is silent and shared: an un-terminated run keeps its slot
/// against the agent's concurrent-run cap, and the only symptom is the
/// NEXT dispatch refusing with 409, paid by whoever comes next rather
/// than by the run that refused (open runs reached 7 against a cap of
/// 6 on the day this was filed).
///
/// Refusing to build is a GOOD outcome — builder rule 15 — and it is
/// the harder ending to record: a green gate writes `gated` by itself
/// through the landing rule, while a refusal has no gate and no rule
/// and must be written by a hand. So this hands over the door, the way
/// the step API's 409 names `PATCH /api/jobs/{id}/metadata` as the way
/// to annotate instead. It stays a two-step form on purpose: the
/// terminal is written by `boss step complete`, the same verb that
/// completes every other step in its row's declared shape, and a
/// `--report --refused` spelling would be a second way to write it
/// and a second thing to keep true.
///
/// `refused` names a stop at the operator's direction as well as the
/// agent's own (backlog 73abfb3a, 2026-09-26): run d71ea876 was stopped
/// at David's request, its reader did not see that case in "an agent
/// that stopped", and filed for a `stopped` terminal. `refused` already
/// records it truly — agent_runs `cancelled`, not `failed` — and the
/// stop's reason is the --report summary this call just put on the
/// packet, so a fifth terminal would be a second way to write one fact.
pub(crate) fn no_terminal_line(short: &str) -> String {
    format!(
        "boss dispatch: run {short} has no terminal yet — `{BUILDING_SLUG}` carries no \
         `result`, so agent_runs would have to assert an outcome the packet does not hold. \
         The report is on the packet. End the run with the outcome it reached — `boss step \
         complete {short} --step {BUILDING_SLUG} --field result=refused` for a run stopped \
         without building, whether its agent stopped or it was stopped at the operator's \
         direction (the report on the packet carries the reason), or `result=delivered` for \
         work that ships no car. A run whose gate is still running needs nothing — its green \
         writes `gated` and this report lands on `{REPORTED_SLUG}` by itself ({LANDING_RULE}), \
         and the hourly clock writes `died` of a gate that never goes green. The agent_runs \
         cost row rides the packet as `{FINISH_RECORD_KEY}` until then: the landing posts it, \
         and a --report made after the refusal writes it"
    )
}

/// The rule that lands a report sent before the run's terminal, named
/// in the lines that used to ask for a second report (b951c00a). The
/// file under `infra/dispatcher/rules/` is held to this name by
/// `the_landing_rule_the_report_names_is_authored`.
pub(crate) const LANDING_RULE: &str = "agent-run-lands-a-report-sent-before-green";

/// The packet key a report sent before the run's terminal stores its
/// `agent_runs` record under, outcome left out — the landing rule's
/// `post_record` (backlog bb32b2a0), held to it by
/// `the_landing_rule_posts_the_record_report_stores`.
pub(crate) const FINISH_RECORD_KEY: &str = "finish_record";

/// What `--report` says of a run whose `reported` step is neither open
/// nor completed — read off the terminal `building` reached, because
/// `reported` opens only on `gated` or `delivered` (backlog 73abfb3a,
/// 2026-09-26).
///
/// It used to say "it opens on the gate's green" of EVERY such run.
/// For a run with no terminal that line was untrue — a run stopped at
/// the operator's direction never gates — and it was printed BEFORE
/// [`no_terminal_line`], the one line that names the verb which ends
/// the run. The reader of run d71ea876 acted on the first line and
/// filed an item asking for a `stopped` terminal that `refused`
/// already is. So a run with no result gets `None` here and the door
/// alone; the green is named only where a green is what the run is at.
///
/// It no longer asks for a second `--report` (backlog b951c00a,
/// 2026-09-28). It used to end "run --report again once the run is at
/// reported", and nothing but a hand ever did: six runs were re-reported
/// that day 32 to 113 minutes after their green, holding slots at the
/// cap meanwhile. The report this call just put on the packet is what
/// `agent-run-lands-a-report-sent-before-green` copies onto the step as
/// it opens, so the line says that and asks for nothing.
pub(crate) fn reported_waiting_line(short: &str, status: &str, run: &Value) -> Option<String> {
    if awaiting_verdict(run) {
        return Some(format!(
            "boss dispatch: run {short}'s `{REPORTED_SLUG}` is {status} — `{BUILDING_SLUG}` ended \
             `{}` at the gate hand-off, and the run waits on `{}` holding no robot slot; the \
             report rides the packet and lands on `{REPORTED_SLUG}` by itself when the green \
             opens it ({LANDING_RULE}), no second --report",
            boss_jobs::gate_handoff::HANDED,
            boss_jobs::gate_handoff::VERDICT_SLUG
        ));
    }
    match building_result(run)? {
        "gated" => Some(format!(
            "boss dispatch: run {short}'s `{REPORTED_SLUG}` is {status} — it opens on the gate's \
             green; the report rides the packet and lands on `{REPORTED_SLUG}` by itself when \
             it opens ({LANDING_RULE}), no second --report"
        )),
        "delivered" => Some(format!(
            "boss dispatch: run {short}'s `{REPORTED_SLUG}` is {status} — `{BUILDING_SLUG}` \
             closed `delivered`, which opens it; the report rides the packet and lands on \
             `{REPORTED_SLUG}` by itself when it opens ({LANDING_RULE}), no second --report"
        )),
        ended => Some(format!(
            "boss dispatch: run {short}'s `{REPORTED_SLUG}` is {status} and does not open — \
             `{BUILDING_SLUG}` ended `{ended}`, and `{REPORTED_SLUG}` opens only on `gated` or \
             `delivered`; the report rides the packet"
        )),
    }
}

/// The car the run produced, off the evidence the landing rule stamped
/// onto `building` (backlog 65c9c05a). `jobs.complete_linked_step`
/// writes the closing packet's own `metadata.branch` under the rule's
/// `evidence_key`: `gate_run` for the gate's green
/// (`agent-run-lands-on-gate-green`), `car` for the arrival one hop
/// later (`agent-run-lands-on-car-merged`). Both name the same branch;
/// the gate one is read first because it fires first, and on
/// 2026-09-19 every one of the 25 landed runs in the system of record
/// carried it while none carried `car` — the second rule is idempotent
/// and writes nothing when the first already completed the step.
///
/// `None` is honest and common: a run that refused or died reached its
/// terminal by hand or by the clock and produced no car, so there is
/// no branch to name. Until this read existed the column was filled by
/// nobody at all — 0 of 24 rows, while `job_id` was 24 of 24 — so
/// answering "what did this car cost" meant going through the run
/// packet on every read.
pub(crate) fn run_branch(run: &Value) -> Option<String> {
    let non_empty = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .filter(|b| !b.is_empty())
            .map(str::to_string)
    };
    let building = crate::envelope::steps(run)
        .into_iter()
        .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some(BUILDING_SLUG))?;
    ["gate_run", "car"]
        .into_iter()
        .find_map(|key| non_empty(building.pointer(&format!("/metadata/{key}/branch"))))
        // A tenant car has neither: its branch is the one its receipt
        // vouches for, in the tenant repo (6a34e9bc).
        .or_else(|| non_empty(run.pointer(&format!("/metadata/{TENANT_RECEIPT_KEY}/branch"))))
}

/// The instant a run began: `briefed`'s completion (the prompt handed
/// over — the same stamp the silence rule reads), else the packet's
/// `opened_at`. One derivation, read by the record's `started_at` and by
/// the transcript slice a report counts from (backlog 4f74727b).
pub(crate) fn run_started_at(run: &Value) -> Option<String> {
    crate::envelope::steps(run)
        .into_iter()
        .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some(BRIEFED_SLUG))
        .and_then(|s| s.get("completed_at").and_then(Value::as_str))
        .map(str::to_string)
        .or_else(|| {
            run.pointer("/metadata/opened_at")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
}

/// The most `agent_runs` rows the earlier-report read asks for. A full
/// page cannot say which report was last — a limit is not a filter —
/// so it refuses rather than bound the slice from part of the table.
const EARLIER_REPORTS_PAGE: usize = 1000;

/// The part of `transcript` this report may count (backlog 4f74727b):
/// after the later of the run's own start and the last report already
/// metered from the same file, up to `now`. The earlier reports are the
/// system of record's — `agent_runs` rows finished since the run began —
/// so a batch of runs from one agent sums to what the agent spent,
/// whoever runs the reports. The transcript's own markers cut it first,
/// when it has them (`transcript_usage::Slice::marked`, backlog 11a0998a).
pub(crate) async fn transcript_slice_at(
    http: &crate::machine_http::MachineClient,
    base: &str,
    actor: &str,
    run_id: &str,
    transcript: &std::path::Path,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<crate::transcript_usage::Slice> {
    let get = |path: String| {
        let signature = crate::identity::Signature::As(actor.to_string());
        async move {
            crate::sor_client::api_at_signed(
                http,
                base,
                reqwest::Method::GET,
                &path,
                None,
                signature,
            )
            .await
        }
    };
    let run = get(format!("/api/jobs/{run_id}"))
        .await?
        .context("the run read returned no body")?;
    let started = run_started_at(&run)
        .with_context(|| format!("run {run_id} has neither a briefed stamp nor opened_at"))?;
    let started = started
        .parse::<chrono::DateTime<chrono::Utc>>()
        .with_context(|| format!("run {run_id} started at {started:?}, which is not an instant"))?;
    // Spelled with `Z`: a `+00:00` in a query string arrives as a space.
    let since = started.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let body = get(format!(
        "/api/agent-runs?since={since}&limit={EARLIER_REPORTS_PAGE}"
    ))
    .await?;
    // The listing's `total` (backlog 11a0998a) says whether the page is
    // the whole answer; a body without one (a server from before it) is
    // judged by the page filling, as before.
    let total = body
        .as_ref()
        .and_then(|b| b.get("total"))
        .and_then(Value::as_u64);
    let rows = crate::train::rows(body)?;
    let partial = match total {
        Some(total) => (rows.len() as u64) < total,
        None => rows.len() >= EARLIER_REPORTS_PAGE,
    };
    if partial {
        bail!(
            "{} agent_runs rows finished since {since} answered of {}, so which report was last \
             from {} cannot be read",
            rows.len(),
            total.map_or("a full page".to_string(), |t| t.to_string()),
            transcript.display()
        );
    }
    let earlier = crate::transcript_usage::earlier_reports(&rows, transcript, run_id, now);
    Ok(crate::transcript_usage::Slice::bounded(
        Some(started),
        earlier,
        now,
    ))
}

/// Where a run's transcript is, as the record says it: the path its
/// launcher wrote (`launch.transcript`), and the layout of the harness
/// its `agent` signs for. The second is `Err` with the reason when the
/// run, the registry or the roster cannot name one.
pub(crate) async fn transcript_source_at(
    http: &crate::machine_http::MachineClient,
    base: &str,
    actor: &str,
    run_id: &str,
    // This process's environment, read at the CLI boundary.
    env: &(dyn Fn(&str) -> Option<std::ffi::OsString> + Sync),
) -> (
    Option<std::path::PathBuf>,
    std::result::Result<crate::transcript_usage::Layout, String>,
) {
    let run = crate::sor_client::api_at_signed(
        http,
        base,
        reqwest::Method::GET,
        &format!("/api/jobs/{run_id}"),
        None,
        crate::identity::Signature::As(actor.to_string()),
    )
    .await
    .ok()
    .flatten();
    let recorded = run
        .as_ref()
        .and_then(|r| {
            r.pointer(&format!(
                "/metadata/{}/transcript",
                crate::dispatch_launch::RECEIPT_KEY
            ))
        })
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .map(std::path::PathBuf::from);
    let layout = async {
        let agent = run
            .as_ref()
            .and_then(|r| r.pointer("/metadata/agent"))
            .and_then(Value::as_str)
            .ok_or("the run names no agent, so no harness is named for its transcript")?
            .to_string();
        let agents = crate::dispatch_launch::agents_at(http, base, actor)
            .await
            .map_err(|e| format!("the agents registry could not be read ({e:#})"))?;
        let id = resolve_agent(&agents, &agent)
            .ok_or_else(|| format!("no agents registry row names {agent}"))?;
        let harnesses =
            crate::harness::read_for_the_verb(crate::brief::repo_root().ok().as_deref())
                .map_err(|e| format!("{e:#}"))?;
        let harness = harnesses.iter().find(|h| h.actor == id).ok_or_else(|| {
            format!(
                "no file under {} signs as {id}, so nothing says where its transcripts land",
                crate::harness::DIR
            )
        })?;
        crate::transcript_usage::Layout::of(harness, env).ok_or_else(|| {
            format!(
                "neither {} nor HOME is set, so harness {}'s transcripts cannot be found",
                harness.transcript.home_env, harness.id
            )
        })
    }
    .await;
    // BELIEVED ONLY UNDER THE HARNESS'S OWN HOME (review f7f0b689, N7).
    // The path comes from packet metadata, which any hand with the
    // metadata door can write; the run marker already keeps another
    // file's turns out of the count, and this keeps the read itself
    // inside the one directory a transcript of this run can be in.
    let recorded = recorded.filter(|path| {
        let inside = layout.as_ref().is_ok_and(|l| {
            let home = std::fs::canonicalize(&l.home).unwrap_or_else(|_| l.home.clone());
            std::fs::canonicalize(path).is_ok_and(|real| real.starts_with(&home))
        });
        if !inside {
            eprintln!(
                "boss dispatch: the run's recorded transcript {} is not under its harness's \
                 transcript home — not read; the search is used instead",
                path.display()
            );
        }
        inside
    });
    (recorded, layout)
}

/// The `agent_runs` record for a run packet: keyed on the run's own id
/// (idempotent), the CPU as its registered id, the model its transcript
/// was billed as (else the one its metadata declared) and the packet
/// off the run's metadata, started when `briefed` completed (the
/// instant the build began — the same stamp the silence rule reads)
/// or when the packet opened, finished at the report. A total-only
/// `--tokens` is recorded in full and priced at the model's declared
/// blend; a split is priced at the card's two rates, and the record
/// says which basis produced the figure. The reporter's own dollar figure rides
/// `detail` beside it, for the comparison, never as the price. The
/// `outcome` is what [`run_outcome`] read off the run's terminal, and
/// the effort it was dispatched at rides `detail` beside the spend,
/// and the `branch` is the car it produced, off the terminal's own
/// evidence ([`run_branch`]) —
/// the two together are what makes reliability-vs-cost a query rather
/// than a guess (backlog 8f1de7bf).
///
/// `outcome` `None` is the record of a run that has reached no terminal
/// yet (backlog bb32b2a0): the key is left OUT, never guessed, and the
/// record is stored on the packet as [`FINISH_RECORD_KEY`] for the
/// landing rule to post with the outcome its firing implies.
pub(crate) fn run_record(
    run: &Value,
    actor_id: &str,
    r: &Report,
    finished_at: chrono::DateTime<chrono::Utc>,
    outcome: Option<&str>,
) -> Result<Value> {
    let run_id = crate::envelope::job_id(run).context("the run has no id")?;
    let md = run.get("metadata").cloned().unwrap_or(Value::Null);
    let text = |k: &str| md.get(k).and_then(Value::as_str).map(str::to_string);
    let started_at = run_started_at(run)
        .with_context(|| format!("run {run_id} has neither a briefed stamp nor opened_at"))?;
    let tokens = match r.counted() {
        Some(Tokens::Split { input, output }) => {
            json!({ "input_tokens": input, "output_tokens": output })
        }
        Some(Tokens::Metered {
            input,
            cache_write,
            cache_read,
            output,
        }) => json!({
            "input_tokens": input,
            "output_tokens": output,
            "cache_read_tokens": cache_read,
            "cache_write_tokens": cache_write,
        }),
        Some(Tokens::Total(t)) => json!({ "total_tokens": t }),
        // A report with no count is still a record of the run, and it
        // says so: an EXPLICIT null, which the API reads as
        // `TokenUsage::Unreported` and stores as a NULL column —
        // unknown, not zero, the same distinction `usd_micros` draws
        // for an unpriced run. Until 2026-09-19 this sent `0` with a
        // `detail.tokens_reported: false` beside it, and 13 of the 42
        // rows then live read as a measurement of zero to any query
        // that did not know to check the flag (backlog 65c9c05a).
        // Omitting the key instead would be refused, which is the
        // point: silence and a stated null are different facts.
        None => json!({ "total_tokens": null }),
    };
    // WHICH MODEL RAN (backlog 6bb85880): the one the transcript's
    // turns were billed as, when the run was metered — not the packet's
    // `model`, which is the agent block's DECLARATION. Until 2026-09-25
    // the declaration was recorded as the fact: every run said
    // `opus-5[1m]` and was priced at Opus 5's rates while its turns said
    // `claude-opus-5-5`. The declaration rides `detail` beside the fact,
    // so a run on another model than its step asked for is visible. A
    // model the card has no row for is recorded as it is and reads as
    // unpriced (the API matches rows exactly), never at a neighbour's
    // rate.
    let declared = text("model");
    let model = r
        .meter
        .as_ref()
        .and_then(|m| m.models.recorded())
        .or_else(|| declared.clone());
    let mut body = json!({
        "run_id": run_id,
        "actor_id": actor_id,
        "model": model,
        "started_at": started_at,
        "finished_at": finished_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "outcome": outcome,
        "job_id": text("packet"),
        "branch": run_branch(run),
        "detail": {
            "agent_run": run_id,
            "step": text("step"),
            // The thinking budget the run was dispatched at, off the
            // packet `resolve` wrote it onto. `detail` rather than a
            // column: it is free-form on purpose, and a field can
            // graduate once the comparison says what it needs.
            "effort": text("effort"),
            // The model the step's agent block asked for; `model` is
            // the one that ran, when the transcript said (6bb85880).
            "declared_model": declared,
            // What the transcript named, or null: NEVER the declaration
            // (backlog 2f7b8c00 — 86 Codex runs read `opus-5[1m]` in the
            // `model` column above, which falls back to the declaration
            // for an unmetered run so the card can still price a typed
            // count; this key does not fall back).
            "observed_model": r.meter.as_ref().and_then(|m| m.models.recorded()),
            "reported_spend_usd": r.spend_usd,
            // No `tokens_reported` flag: the column says it now. The
            // flag existed because a zero could not, and keeping both
            // would be the same fact in two places with nothing
            // holding them equal (CLAUDE.md §9a). Rows written before
            // 2026-09-19 still carry it, and for that window it is the
            // only way to read a 0 correctly — see backlog 65c9c05a
            // and fd5ce137, which covers the pre-instrumentation era.
        },
    });
    if let (Some(dst), Some(src)) = (body.as_object_mut(), tokens.as_object()) {
        dst.extend(src.clone());
    }
    if outcome.is_none()
        && let Some(dst) = body.as_object_mut()
    {
        dst.remove("outcome");
    }
    // The call count the record has carried since its first day and no
    // report ever filled (backlog 2f23f4c6): a metered run's transcript
    // counts them. An unmetered run leaves the key out, as before.
    if let (Some(m), Some(dst)) = (&r.meter, body.as_object_mut()) {
        dst.insert(
            "tool_calls".into(),
            json!(u32::try_from(m.profile.tool_calls).unwrap_or(u32::MAX)),
        );
    }
    // Where a metered count came from, and the two readings that make
    // it checkable (backlog e6b2066f): the final context — the figure a
    // harness total reports — and the typed count it superseded, both
    // BESIDE the record and never as it. A 1-hour cache write is priced
    // at the card's 5-minute rate, so its count says the price is a
    // floor.
    if let (Some(m), Some(detail)) = (
        &r.meter,
        body.get_mut("detail").and_then(Value::as_object_mut),
    ) {
        detail.insert(
            "metered".into(),
            json!({
                "transcript": m.path.display().to_string(),
                "turns": m.usage.turns,
                "final_context_tokens": m.usage.final_context,
                "cache_write_1h_tokens": m.usage.cache_write_1h,
                "typed_tokens": r.tokens.map(Tokens::total),
                // The two readings `model` was derived from, verbatim.
                "model_ids": m.models.billed,
                "model_identity": m.models.identity,
                // WHICH LINES were counted (backlog 4f74727b): turns
                // after `after` and at or before `until`, judged by each
                // turn's first line — enough to re-derive the figure
                // from the file. `zero_reason` says why a read made
                // found none of this run's turns.
                "after": m.slice.after.map(|t| t.to_rfc3339()),
                "after_by": m.slice.after_by,
                "until": m.slice.until.map(|t| t.to_rfc3339()),
                // The report, or the next run's marker (backlog 11a0998a).
                "until_by": m.slice.until_by,
                "first_line": m.slice.first_line,
                "last_line": m.slice.last_line,
                "zero_reason": m.slice.zero_reason,
            }),
        );
    }
    Ok(body)
}

/// The three token columns of a recorded row, read back as the shape
/// the reporter was in. One derivation, from the row's own keys — a
/// split when both halves are there, the bare total otherwise, and
/// `None` for a row that states it holds no count.
pub(crate) fn row_tokens(row: &Value) -> Option<Tokens> {
    let n = |k: &str| row.get(k).and_then(Value::as_u64);
    match (
        n("input_tokens"),
        n("output_tokens"),
        n("cache_read_tokens"),
        n("cache_write_tokens"),
    ) {
        (Some(input), Some(output), Some(cache_read), Some(cache_write)) => Some(Tokens::Metered {
            input,
            cache_write,
            cache_read,
            output,
        }),
        (Some(input), Some(output), _, _) => Some(Tokens::Split { input, output }),
        _ => n("total_tokens").map(Tokens::Total),
    }
}

/// A count in the words the caller gave it, so two of them can be set
/// side by side and the difference read without arithmetic.
pub(crate) fn tokens_phrase(t: Option<Tokens>) -> String {
    match t {
        Some(Tokens::Split { input, output }) => format!("{input} in / {output} out"),
        Some(Tokens::Metered {
            input,
            cache_write,
            cache_read,
            output,
        }) => format!(
            "{input} in / {cache_write} cache write / {cache_read} cache read / {output} out"
        ),
        Some(Tokens::Total(total)) => format!("{total} total, unsplit"),
        None => "no count at all".to_string(),
    }
}

/// What a row's figure is and what it rests on — through the record's
/// own rule ([`boss_jobs::agent_runs::pricing_basis`]), never a second
/// copy of it here, so a blended figure is never printed as a measured
/// one (design 91a9bfe7).
fn price_phrase(
    priced: Option<u64>,
    basis: Option<PricingBasis>,
    held: Option<Tokens>,
    model: Option<&str>,
) -> String {
    let dollars = |m: u64| format!("${:.4}", m as f64 / 1_000_000.0);
    match (priced, basis) {
        // Four counts and no price: the one thing missing is a row for
        // the model (backlog 6bb85880). Say which, and that nothing
        // stands in for it.
        (None, _) if matches!(held, Some(Tokens::Metered { .. })) => format!(
            "unpriced — METERED, but the rate card has no row for `{}` with all four rates: a \
             model is priced at its own row or not at all, never a neighbour's rate. A price \
             arrives by migration, read from the published rate",
            model.unwrap_or("(no model)")
        ),
        (Some(m), Some(PricingBasis::Blended)) => format!(
            "at {} — BLENDED, not measured: a bare total priced at the model's declared \
             input/output ratio (rate card)",
            dollars(m)
        ),
        (Some(m), Some(PricingBasis::Split)) => {
            format!("at {} (rate card, measured split)", dollars(m))
        }
        (Some(m), Some(PricingBasis::Metered)) => format!(
            "at {} (rate card, METERED: four counts summed from the run's transcript)",
            dollars(m)
        ),
        // Priced, but the row carries no count this build can read, so
        // the figure is stated and the claim about it is not: naming a
        // basis here would be guessing one.
        (Some(m), None) => format!(
            "at {} (rate card; basis unread — GET /api/agent-runs says which)",
            dollars(m)
        ),
        (None, _) => "unpriced — nothing on the rate card could price it: no row for the model, \
             no declared blend for a total-only count, or no count at all"
            .to_string(),
    }
}

/// What `POST /api/agent-runs` answered, said back in the caller's own
/// terms. `Ok` is a line to print; `Err` is a refusal.
///
/// The row is insert-once on `run_id` (`ON CONFLICT (run_id) DO
/// NOTHING`), and the POST says which it did: `recorded: false` is a
/// second report collapsing onto the record already there. Until
/// 2026-09-22 this verb ignored that flag and printed the HELD row's
/// price as though it described the command just run — on run 54f43757
/// a report carrying `--tokens 300000,17000` was answered "unpriced —
/// a total-only token count", which was true of the first report an
/// hour earlier and of nothing the caller had done, and the split went
/// nowhere in silence (backlog b4fd594e).
///
/// A row that holds NO count is the exception (backlog b5a3a174): it
/// prices nothing, so the door lets the first report carrying a count
/// replace it — `recorded: true, replaced: true` — and this says so. On
/// 2026-10-08 every run landed on such a row a minute before its own
/// report, and each report was refused below with its real usage in
/// hand: 21 of the day's 56 rows read no count or $0.
///
/// Against a row that holds a count, two second reports, two different
/// facts, so two answers:
///   - the SAME count is a retry, which is what the idempotent
///     `run_id` is for — stated, not refused, and carrying no advice,
///     because nothing the caller can send would move the row;
///   - a DIFFERENT count is a correction, and nothing edits an
///     `agent_runs` row today. It is REFUSED, naming both figures and
///     the packet that now disagrees with the row, rather than
///     restating the rule. A silent no-op is the one forbidden failure
///     mode (CLAUDE.md: no evidence is not a pass); a loud refusal is
///     not, and it leaves the operator holding a figure they can see
///     the record does not have. Making the record TAKE the correction
///     is a bigger change than a message — the insert-once contract,
///     its event replay guard and the rebuilder's own `DO NOTHING` all
///     rest on it — and it wants its own decision, not a builder's
///     aside.
pub(crate) fn record_line(
    short: &str,
    actor_id: &str,
    out: Option<&Value>,
    r: &Report,
) -> std::result::Result<String, String> {
    let row = out.and_then(|o| o.get("run"));
    let priced = row
        .and_then(|v| v.get("usd_micros"))
        .and_then(Value::as_u64);
    let held = row.and_then(row_tokens);
    let usage = held.map_or(TokenUsage::Unreported, Tokens::usage);
    let basis = boss_jobs::agent_runs::pricing_basis(usage, priced);
    let model = row.and_then(|v| v.get("model")).and_then(Value::as_str);
    let phrase = price_phrase(priced, basis, held, model);

    if out.and_then(|o| o.get("recorded")).and_then(Value::as_bool) != Some(false) {
        let mut line =
            format!("boss dispatch: agent_runs holds run {short} for {actor_id} {phrase}");
        // THE ROW THIS REPORT REPLACED (backlog b5a3a174): the run had
        // landed before its report, on a row holding no count, and the
        // door let this one take its place. Said, because the caller
        // should know the record held something else a moment ago.
        if out.and_then(|o| o.get("replaced")).and_then(Value::as_bool) == Some(true) {
            let was = row
                .and_then(|v| v.pointer("/detail/replaced/recorded_at"))
                .and_then(Value::as_str)
                .unwrap_or("earlier");
            line.push_str(&format!(
                ". This report REPLACED the row recorded {was}, which held no count: the run \
                 ended before its report arrived. The row it replaced is kept on this one as \
                 `detail.replaced`, and a row that holds a count is not replaced again"
            ));
        }
        match basis {
            Some(PricingBasis::Metered) => {}
            // Already metered; the phrase names the missing row.
            None if matches!(held, Some(Tokens::Metered { .. })) => {}
            // A typed count was all the record had: say how to meter
            // the run instead (backlog e6b2066f).
            Some(_) => line.push_str(
                ". Not metered: pass --transcript <the run's subagent transcript> and its four \
                 counts are priced instead",
            ),
            None if priced.is_none() => line.push_str(
                ". The run is recorded in full either way; pass --transcript <the run's \
                 subagent transcript> to meter it",
            ),
            None => {}
        }
        return Ok(line);
    }

    let at = row
        .and_then(|v| v.get("recorded_at"))
        .and_then(Value::as_str)
        .unwrap_or("an earlier report");
    if held == r.counted() {
        return Ok(format!(
            "boss dispatch: agent_runs already held run {short} for {actor_id} {phrase}, \
             recorded {at}. This report carries the same count, so the row is unchanged — it is \
             insert-once on run_id, and a retry collapses onto the record already there"
        ));
    }
    Err(format!(
        "agent_runs already holds run {short} for {actor_id} {phrase}, recorded {at} by an \
         earlier --report, and this report did NOT change it: the row is insert-once on run_id \
         and no verb edits one. The row holds {}; this report gave {} — the figure you just gave \
         is the one the record does not have. The handback IS on the run packet, so the packet \
         and the row now disagree about the same run. Read the row as first reported, not as \
         this command's answer; correcting a recorded cost needs a record that can take a \
         correction (backlog b4fd594e)",
        tokens_phrase(held),
        tokens_phrase(r.counted()),
    ))
}

/// A tenant run's receipt as `--report` takes it (design fd8b5143,
/// backlog 6a34e9bc): the `boss tenant check` output, read from the
/// file the run wrote it to — copied, never retyped — and the branch
/// and full sha that output vouches for.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TenantReceipt {
    pub check: String,
    pub branch: String,
    pub sha: String,
}

impl TenantReceipt {
    /// As it rides the run packet, under [`TENANT_RECEIPT_KEY`].
    pub(crate) fn to_value(&self) -> Value {
        json!({ "branch": self.branch, "sha": self.sha, "check": self.check })
    }

    fn from_value(v: &Value) -> Option<Self> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        Some(Self {
            check: s("check")?,
            branch: s("branch")?,
            sha: s("sha")?,
        })
    }

    /// Why this receipt cannot land a run, or `None` when it can: the
    /// check must PASS in the shape the check prints it, the sha must
    /// be a full one read from git, and the branch must not be the ref
    /// the instance lands on — a tenant builder pushes a branch, and
    /// main moves only through `merge-tenant-main`.
    fn refusal(&self, tenant_ref: Option<&str>) -> Option<String> {
        if let Err(why) = crate::tenant::passing_receipt(&self.check) {
            return Some(format!(
                "the receipt is not a passing `boss tenant check`: {why}"
            ));
        }
        let full_sha =
            self.sha.len() == 40 && self.sha.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'));
        if !full_sha {
            return Some(format!(
                "`{}` is not a full commit sha — read it from git (`git rev-parse HEAD` in the \
                 tenant worktree), never typed",
                self.sha
            ));
        }
        let branch = self.branch.trim();
        if branch.is_empty() || Some(branch) == tenant_ref {
            return Some(format!(
                "the branch `{branch}` is not a tenant car's: the car is a branch of its own, \
                 and the instance's `{}` moves only through merge-tenant-main on David's \
                 approval",
                tenant_ref.unwrap_or("ref")
            ));
        }
        None
    }
}

/// The `result` a run's `building` step was completed with, if it was —
/// or, for a run `handed` to its gate (backlog 87d1ae40), the result its
/// `verdict` step was completed with, which is where such a run's ending
/// is written (`None` while the verdict waits). `handed` itself is not
/// an ending: the builder station finished, the run did not.
pub(crate) fn building_result(run: &Value) -> Option<&str> {
    let ended = |slug: &str| {
        crate::envelope::steps(run)
            .into_iter()
            .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some(slug))
            .filter(|s| s.get("status").and_then(Value::as_str) == Some("completed"))
            .and_then(|s| s.pointer("/metadata/result").and_then(Value::as_str))
    };
    match ended(BUILDING_SLUG)? {
        handed if handed == boss_jobs::gate_handoff::HANDED => {
            ended(boss_jobs::gate_handoff::VERDICT_SLUG)
        }
        result => Some(result),
    }
}

/// Is `run` handed to its gate and still waiting on the verdict
/// (backlog 87d1ae40)? Such a run has reached no terminal, and that is
/// not a run to end by hand: its gate's verdict ends it.
fn awaiting_verdict(run: &Value) -> bool {
    let steps = crate::envelope::steps(run);
    let step = |slug: &str| {
        steps
            .iter()
            .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some(slug))
    };
    step(BUILDING_SLUG).is_some_and(|b| {
        b.get("status").and_then(Value::as_str) == Some("completed")
            && b.pointer("/metadata/result").and_then(Value::as_str)
                == Some(boss_jobs::gate_handoff::HANDED)
    }) && step(boss_jobs::gate_handoff::VERDICT_SLUG)
        .is_some_and(|v| v.get("status").and_then(Value::as_str) != Some("completed"))
}

/// The writes that end an ANALYST run's `building` as `delivered`: its
/// id, the merge-door body and the status PUT. `None` unless the run's
/// profile is `analyst`, its `building` is still active, and the step
/// it was dispatched to reads completed on `dispatched` (its packet).
///
/// THE BACKSTOP, NOT THE ENDING (backlogs 7b5195ea, 5ad1a4ed).
/// `agent-run-delivers-when-its-step-is-done` ends such a run the moment
/// its step completes; on 2026-11-08 that write was refused for want of
/// the claim id, and an analyst run opened at triage held a robots:opus
/// slot 28 minutes beside the builder it routed to. `--report` is the
/// one act every run performs, so it ends what the rule did not — from
/// the same evidence the rule reads (the dispatched step, completed on
/// its packet), never from the report's own say-so. Only an analyst:
/// a builder's run is landed by its gate, and a reviewer's delivery
/// needs its recorded verdict (the rule's `target_when`).
pub(crate) fn analyst_delivery(run: &Value, dispatched: &Value) -> Option<(String, Value, Value)> {
    let md = run.get("metadata")?;
    if md.get("profile").and_then(Value::as_str) != Some("analyst") {
        return None;
    }
    let building = crate::envelope::steps(run)
        .into_iter()
        .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some(BUILDING_SLUG))
        .filter(|s| s.get("status").and_then(Value::as_str) == Some("active"))?;
    let slug = md.get("step").and_then(Value::as_str)?;
    let done = crate::envelope::steps(dispatched)
        .into_iter()
        .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some(slug))
        .filter(|s| s.get("status").and_then(Value::as_str) == Some("completed"))?;
    let patch = json!({
        "result": "delivered",
        "delivered": {
            "packet": dispatched.get("id"),
            "step": done.get("id"),
            "by": "boss dispatch --report",
        },
    });
    let put = boss_jobs::flow_resources::exiting(building, completed());
    Some((building.get("id")?.as_str()?.to_string(), patch, put))
}

/// Apply [`analyst_delivery`] to `run` and hand back the run as it then
/// stands. A run it does not apply to is returned untouched, with no
/// read of its packet. A write refused because the delivery rule ended
/// `building` in the meantime is no failure: the read-back says so.
async fn end_delivered_analyst<F, Fut>(api_at: &F, run_id: &str, run: Value) -> Result<Value>
where
    F: Fn(reqwest::Method, String, Option<Value>) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
{
    use reqwest::Method;
    let analyst = run.pointer("/metadata/profile").and_then(Value::as_str) == Some("analyst");
    let Some(packet) = run
        .pointer("/metadata/packet")
        .and_then(Value::as_str)
        .filter(|_| analyst)
    else {
        return Ok(run);
    };
    let short = &run_id[..8.min(run_id.len())];
    let dispatched = api_at(Method::GET, format!("/api/jobs/{packet}"), None)
        .await
        .with_context(|| format!("reading packet {packet}, the one run {short} was dispatched to"))?
        .context("the packet read returned no body")?;
    let Some((sid, patch, put)) = analyst_delivery(&run, &dispatched) else {
        return Ok(run);
    };
    let path = format!("/api/jobs/{run_id}/steps/{sid}");
    let wrote = match api_at(Method::PATCH, format!("{path}/metadata"), Some(patch)).await {
        Ok(_) => api_at(Method::PUT, path, Some(put)).await.map(|_| ()),
        Err(e) => Err(e),
    };
    let after = api_at(Method::GET, format!("/api/jobs/{run_id}"), None)
        .await?
        .context("the run read-back returned no body")?;
    match (wrote, building_result(&after)) {
        (Ok(()), _) => eprintln!(
            "boss dispatch: run {short} delivered — its step reads completed on {packet}, so \
             `{BUILDING_SLUG}` is ended and its claim freed"
        ),
        (Err(_), Some(_)) => {}
        (Err(e), None) => {
            return Err(e.context(format!(
                "ending run {short}'s `{BUILDING_SLUG}` as delivered; the report is on the packet"
            )));
        }
    }
    Ok(after)
}

/// The landing rule's evidence key on `building`: the gate-run whose
/// green landed the run (`agent-run-lands-on-gate-green`'s
/// `evidence_key`), read here as `gate_run.id`
/// (`boss_jobs::gate_handoff::EVIDENCE_ID`), or as `gate_run.car` when
/// that is absent ([`LEGACY_LANDING_ID`]).
const LANDING_EVIDENCE_KEY: &str = "gate_run";

/// The key the landing rule named the gate-run under before v4 (backlog
/// 65d7de09). Still read: a rollout can leave a half-landing the
/// previous rule wrote for a `--report` built after the move, and the
/// record keeps historical keys rather than rewriting them (review
/// 45b35c34 on car d81109d0, 2026-11-25).
const LEGACY_LANDING_ID: &str = "car";

/// The `building` step of `run` when it is still ACTIVE yet already
/// reads `result = gated` and names, under the landing rule's evidence
/// key, the gate-run that landed it — with that gate-run's id.
/// `Ok(None)` for every other run, which is every run a landing
/// completed. `Err` names a step whose evidence names two DIFFERENT
/// gate-runs under the new key and the old one: neither can be chosen
/// over the other from the step alone, so nothing repairs it.
fn half_landed_building(run: &Value) -> Result<Option<(&Value, &str)>, String> {
    let Some(building) = crate::envelope::steps(run)
        .into_iter()
        .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some(BUILDING_SLUG))
        .filter(|s| s.get("status").and_then(Value::as_str) == Some("active"))
        .filter(|s| s.pointer("/metadata/result").and_then(Value::as_str) == Some("gated"))
    else {
        return Ok(None);
    };
    let named = |key: &str| {
        building
            .pointer(&format!("/metadata/{LANDING_EVIDENCE_KEY}/{key}"))
            .and_then(Value::as_str)
            .filter(|g| !g.trim().is_empty())
    };
    let new = boss_jobs::gate_handoff::EVIDENCE_ID;
    match (named(new), named(LEGACY_LANDING_ID)) {
        (Some(id), Some(car)) if id != car => Err(format!(
            "its `{LANDING_EVIDENCE_KEY}` names gate-run {id} under `{new}` and gate-run {car} \
             under `{LEGACY_LANDING_ID}`"
        )),
        (Some(gate), _) | (None, Some(gate)) => Ok(Some((building, gate))),
        (None, None) => Ok(None),
    }
}

/// The status PUT that ends a builder run's `building` as its landing
/// rule left it — its id and the body naming the claim it holds — or
/// `None` unless `gate`, as the jobs API serves it NOW, proves the
/// landing: the very gate-run the step names, closed, its verdict
/// green, and launched for this run.
///
/// THE HALF-LANDING (backlog 45a96e15, measured 2026-11-10). The
/// landing rule writes in two steps, the evidence through the merge
/// door and then the status PUT, and a refused PUT leaves the first
/// write behind. Run 056cc3d1's gate went green at 05:04Z on
/// 2026-11-09; the rule merged `result = gated` and `gate_run`, and the
/// PUT was refused `resource-lease-expired` (the lease had been swept
/// at 04:55Z; ad1c3af2 lifted that refusal at 21:42Z). Nothing fires
/// for that green again, the silence rule spares a run its gate proved,
/// and `--report` read only a COMPLETED building's result, so runs
/// 056cc3d1 and d659981f stood open at `building` with their cars
/// landed. `--report` is the one act every run performs, so, like
/// [`analyst_delivery`], it ends what the rule did not, from the same
/// evidence the rule read — the gate's own record, never the step's
/// say-so, which a merge can write. Nothing else is written: the
/// evidence is already on the step.
pub(crate) fn gated_landing(run: &Value, gate: &Value) -> Option<(String, Value)> {
    let (building, gate_id) = half_landed_building(run).ok().flatten()?;
    let text = |v: &Value, p: &str| v.pointer(p).and_then(Value::as_str).map(str::to_string);
    let proves = text(gate, "/id").as_deref() == Some(gate_id)
        && text(gate, "/kind").as_deref() == Some(boss_jobs::regions::GATE_RUN_KIND)
        && text(gate, "/status").as_deref() == Some("closed")
        && text(gate, &format!("/metadata/{}", crate::gate::AGENT_RUN_KEY))
            == text(run, "/id").filter(|id| !id.is_empty())
        && boss_jobs::stranded::any_green(
            crate::envelope::steps(gate)
                .into_iter()
                .filter_map(|s| s.get("metadata")),
        );
    if !proves {
        return None;
    }
    let put = boss_jobs::flow_resources::exiting(building, completed());
    Some((building.get("id")?.as_str()?.to_string(), put))
}

/// Apply [`gated_landing`] to `run` and hand back the run as it then
/// stands. A run whose `building` names no half-landing is returned
/// untouched, with no read; one whose named gate does not prove it is
/// returned untouched too, and the no-terminal line that follows says
/// what to do. A PUT refused because something else ended `building`
/// in the meantime is no failure: the read-back says so.
async fn end_landed_builder<F, Fut>(api_at: &F, run_id: &str, run: Value) -> Result<Value>
where
    F: Fn(reqwest::Method, String, Option<Value>) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
{
    use reqwest::Method;
    let short = &run_id[..8.min(run_id.len())];
    let gate_id = match half_landed_building(&run) {
        Ok(Some((_, gate_id))) => gate_id,
        Ok(None) => return Ok(run),
        // Conflicting evidence is refused, not resolved: no gate is read
        // and nothing is written (review 45b35c34).
        Err(why) => {
            eprintln!(
                "boss dispatch: run {short}'s `{BUILDING_SLUG}` reads `gated` but {why} — \
                 refused, left as it stands"
            );
            return Ok(run);
        }
    };
    let gate_id = gate_id.to_string();
    let gate = api_at(Method::GET, format!("/api/jobs/{gate_id}"), None)
        .await
        .with_context(|| {
            format!("reading gate-run {gate_id}, the one run {short}'s landing names")
        })?
        .context("the gate-run read returned no body")?;
    let Some((sid, put)) = gated_landing(&run, &gate) else {
        eprintln!(
            "boss dispatch: run {short}'s `{BUILDING_SLUG}` reads `gated` but gate-run {gate_id} \
             does not prove it (closed, green, launched for this run) — left as it stands"
        );
        return Ok(run);
    };
    let wrote = api_at(
        Method::PUT,
        format!("/api/jobs/{run_id}/steps/{sid}"),
        Some(put),
    )
    .await
    .map(|_| ());
    let after = api_at(Method::GET, format!("/api/jobs/{run_id}"), None)
        .await?
        .context("the run read-back returned no body")?;
    match (wrote, building_result(&after)) {
        (Ok(()), _) => eprintln!(
            "boss dispatch: run {short} landed — gate-run {gate_id} closed green for it, so \
             `{BUILDING_SLUG}` is ended as `gated` and its claim freed"
        ),
        (Err(_), Some(_)) => {}
        (Err(e), None) => {
            return Err(e.context(format!(
                "ending run {short}'s `{BUILDING_SLUG}` as gated; the report is on the packet"
            )));
        }
    }
    Ok(after)
}

/// THE TENANT RECEIPT DOOR (design fd8b5143, backlog 6a34e9bc). What
/// `--report` records of a tenant receipt — `Ok(Some)` the receipt to
/// write, `Ok(None)` nothing — or the refusal, decided before any write.
///
/// A tenant car has no gate, so no green can say its tree is sound; the
/// run lands instead on `delivered` and the check's own output, copied.
/// That is the whole of the protocol's evidence for the build, so a
/// tenant run (one whose packet carries `tenant_repo`, written at
/// dispatch) that reached `delivered` is REFUSED a report without a
/// receipt that PASSES — the one given, or one an earlier report
/// already put on the packet. A receipt offered for a run that is not a
/// tenant run is refused too: it would be recorded against nothing,
/// which is a flag that looks honoured and was not.
pub(crate) fn tenant_receipt_verdict(
    short: &str,
    run: &Value,
    given: Option<&TenantReceipt>,
) -> std::result::Result<Option<Value>, String> {
    let md = run.get("metadata");
    let text = |k: &str| {
        md.and_then(|m| m.get(k))
            .and_then(Value::as_str)
            .filter(|v| !v.trim().is_empty())
    };
    let Some(repo) = text(TENANT_REPO_KEY) else {
        return match given {
            Some(_) => Err(format!(
                "run {short} carries no metadata.{TENANT_REPO_KEY}, so it is not a tenant-builder \
                 run and a tenant receipt would be recorded against nothing — drop \
                 --tenant-check-file, or report the tenant run it belongs to"
            )),
            None => Ok(None),
        };
    };
    let tenant_ref = text(TENANT_REF_KEY);
    if let Some(r) = given {
        return match r.refusal(tenant_ref) {
            Some(why) => Err(format!(
                "run {short} builds in {repo}, and its receipt is refused — nothing recorded: \
                 {why}"
            )),
            None => Ok(Some(r.to_value())),
        };
    }
    if building_result(run) != Some("delivered") {
        return Ok(None);
    }
    let held = md
        .and_then(|m| m.get(TENANT_RECEIPT_KEY))
        .and_then(TenantReceipt::from_value);
    match held.as_ref().map(|r| r.refusal(tenant_ref)) {
        Some(None) => Ok(None),
        held_why => Err(format!(
            "run {short} ended `delivered` in {repo}, and a tenant run lands on a copied `boss \
             tenant check` PASS, not on a gate — nothing recorded. {}Pass the check output the \
             run wrote: --tenant-check-file <its tenant-check.txt> --tenant-branch <branch> \
             --tenant-sha <full sha>",
            match held_why {
                Some(Some(why)) => format!("The receipt on the packet does not stand: {why}. "),
                _ => "No receipt is on the packet. ".to_string(),
            }
        )),
    }
}

/// The report, against an explicit base, for a run with no tenant
/// receipt — the seam the wire tests go through. The verb itself calls
/// [`report_with_receipt_at`], so this exists only under test.
#[cfg(test)]
pub(crate) async fn report_at(
    http: &crate::machine_http::MachineClient,
    base: &str,
    run_ref: &str,
    report: &Report,
    scratch: Option<&crate::scratch_target::Scratch>,
    actor: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<()> {
    report_with_receipt_at(
        http,
        base,
        run_ref,
        report,
        None,
        scratch,
        &crate::dispatch_worker::NoWorker,
        actor,
        now,
    )
    .await
}

/// [`report_at`] carrying a tenant run's receipt (6a34e9bc).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn report_with_receipt_at(
    http: &crate::machine_http::MachineClient,
    base: &str,
    run_ref: &str,
    report: &Report,
    tenant: Option<&TenantReceipt>,
    scratch: Option<&crate::scratch_target::Scratch>,
    workers: &dyn crate::dispatch_worker::Workers,
    actor: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<()> {
    use reqwest::Method;
    let api_at = |method: Method, path: String, body: Option<Value>| {
        let signature = crate::identity::Signature::As(actor.to_string());
        async move { crate::sor_client::api_at_signed(http, base, method, &path, body, signature).await }
    };

    let run_id = crate::job::fetch_and_resolve(http, run_ref).await?;
    let run = api_at(Method::GET, format!("/api/jobs/{run_id}"), None)
        .await?
        .context("the run read returned no body")?;
    let short = &run_id[..8.min(run_id.len())];
    let kind = run.get("kind").and_then(Value::as_str).unwrap_or("?");
    if kind != RUN_KIND {
        bail!(
            "{short} is a {kind}, not an {RUN_KIND} — --report takes the run `boss dispatch` printed"
        );
    }

    // THE TENANT RECEIPT DOOR (6a34e9bc), before any write: a tenant run
    // that ended `delivered` lands on a copied PASS or not at all.
    let receipt =
        tenant_receipt_verdict(short, &run, tenant).map_err(|e| anyhow::anyhow!("{e}"))?;

    // The run as it stands once this report is on it, so the finish
    // record names the tenant branch the report puts there ([`run_branch`]).
    let with_receipt = |run: Value| match &receipt {
        Some(r) => {
            let mut held = run;
            held["metadata"][TENANT_RECEIPT_KEY] = r.clone();
            held
        }
        None => run,
    };
    let run = with_receipt(run);

    // WHO RAN IT: the registered id the finish record names. A run with
    // no terminal yet reads it BEFORE the report is written, because it
    // stores its record IN the report's own write (below); a run with
    // one reads it after, where it always did. A failure is held, not
    // raised, so the handback still reaches the packet.
    let resolve_actor = || async {
        let login = run
            .pointer("/metadata/agent")
            .and_then(Value::as_str)
            .with_context(|| format!("run {short} names no agent"))?;
        let agents =
            crate::train::rows(api_at(Method::GET, "/api/agents".to_string(), None).await?)?;
        resolve_agent(&agents, login).with_context(|| {
            format!(
                "run {short} signs as {login:?}, which no agents row names — register it (an \
                 `[[agent]]` in seeds/agents.toml with that login among its aliases, then `boss \
                 tenant publish`) so the run's record can name its CPU; the report itself is on \
                 the packet"
            )
        })
    };
    let early_actor: Option<Result<String>> = match run_outcome(&run) {
        None => Some(resolve_actor().await),
        Some(_) => None,
    };

    // THE RECORD FIRST: the handback rides the packet whether or not
    // the green has opened `reported` yet (rule 8 of the builder
    // rules: the report arrives at gate launch, ten minutes earlier).
    //
    // A run with no terminal yet carries its finish record in the SAME
    // write (review de8a09bd B2): the landing rule completes `reported`
    // as soon as `report` is on the packet, so a record stored in a
    // second write, seconds later, lost every green that fell in the gap
    // — the landing found `report`, posted nothing, and closed the step.
    // One write, and the landing sees both or neither.
    let mut patch = report_patch(report);
    // WHICH MODEL RAN, said beside which was asked for (backlog
    // 2f7b8c00): the transcript's word or `null`, never the declaration
    // copied across — and said out loud, because 86 Codex runs recorded
    // the declared default as though it had run.
    let observed_model = model_observed(&run, report);
    eprintln!(
        "boss dispatch: run {} — {}",
        &run_id[..8.min(run_id.len())],
        observed_model["says"].as_str().unwrap_or_default()
    );
    patch[MODEL_OBSERVED_KEY] = observed_model;
    if let Some(r) = &receipt {
        patch[TENANT_RECEIPT_KEY] = r.clone();
    }
    let unstored = match &early_actor {
        Some(Ok(actor_id)) => match run_record(&run, actor_id, report, now, None) {
            Ok(record) => {
                patch[FINISH_RECORD_KEY] = record;
                None
            }
            Err(e) => Some(e),
        },
        _ => None,
    };
    api_at(
        Method::PATCH,
        format!("/api/jobs/{run_id}/metadata"),
        Some(patch),
    )
    .await
    .with_context(|| format!("recording the report on run {short}"))?;

    // A GREEN BETWEEN THE READ AND THE WRITE (backlog 9f9eee7d, review
    // de8a09bd N2). A run read with no terminal can be landed by its
    // gate's green before the write above arrives: `reported` opens,
    // the landing rule fires on a packet holding no report and leaves
    // the step alone, and nothing fires for that step again — so the
    // run held a slot with its report on it. Read the run back AFTER
    // the write: if it has reached a terminal, the steps below act on
    // what it is now — a `reported` still open is completed from this
    // report, exactly as the landing would have, and the cost row is
    // posted with the outcome. Both sides are idempotent: a landing
    // that fires after this finds the step closed, and the row is
    // insert-once on `run_id`.
    let run = match early_actor {
        Some(_) => with_receipt(
            api_at(Method::GET, format!("/api/jobs/{run_id}"), None)
                .await
                .with_context(|| {
                    format!(
                        "reading run {short} back after the report; the report is on the packet"
                    )
                })?
                .context("the run read-back returned no body")?,
        ),
        // `resolve_actor` still borrows the first read.
        None => run.clone(),
    };

    // AN ANALYST'S RUN ENDS AT ITS STEP'S RECORD ([`analyst_delivery`],
    // backlogs 7b5195ea and 5ad1a4ed): a `building` the delivery rule
    // left active is ended here, naming its claim, so `reported` opens
    // below and the run's robot slot is freed.
    let run = end_delivered_analyst(&api_at, &run_id, run).await?;
    // A REVIEWER'S RUN ENDS AT ITS RECORDED VERDICT
    // ([`crate::dispatch_reviewed`], backlog 2f659225), its worker
    // retired first. What stops that is raised at the end: such a run
    // has no terminal, so it reaches the branch below that says so.
    let (run, unended) =
        crate::dispatch_reviewed::end_at(workers, http, base, &run_id, run, actor).await;
    // A BUILDER'S RUN ENDS AT ITS GATE'S GREEN ([`gated_landing`],
    // backlog 45a96e15): a `building` its landing rule wrote `gated`
    // on and could not complete is ended here, naming its claim.
    let run = end_landed_builder(&api_at, &run_id, run).await?;

    let reported = crate::envelope::steps(&run)
        .into_iter()
        .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some(REPORTED_SLUG))
        .cloned()
        .with_context(|| format!("run {short} has no `{REPORTED_SLUG}` step"))?;
    let line = crate::envelope::step_line(&reported);
    let run = if line.now {
        let step_id = reported
            .get("id")
            .and_then(Value::as_str)
            .context("the reported step has no id")?;
        api_at(
            Method::PATCH,
            format!("/api/jobs/{run_id}/steps/{step_id}/metadata"),
            Some(reported_writes(report)),
        )
        .await
        .with_context(|| format!("recording the report on `{REPORTED_SLUG}` of run {short}"))?;
        match api_at(
            Method::PUT,
            format!("/api/jobs/{run_id}/steps/{step_id}"),
            Some(completed()),
        )
        .await
        {
            Ok(_) => {
                eprintln!(
                    "boss dispatch: run {short} reported — `{REPORTED_SLUG}` completed, the run lands on it"
                );
                run
            }
            // The landing rule completes `reported` from the same report
            // the moment it opens, so this PUT can lose to it: the
            // record says which ([`crate::dispatch_report_race`],
            // backlog 3b7f4f1e).
            Err(lost) => with_receipt(
                crate::dispatch_report_race::settled(&api_at, &run_id, report, lost).await?,
            ),
        }
    } else if line.status == "completed" {
        eprintln!(
            "boss dispatch: run {short} already reported — `{REPORTED_SLUG}` is completed; the record was refreshed"
        );
        run
    } else {
        if let Some(waiting) = reported_waiting_line(short, &line.status, &run) {
            eprintln!("{waiting}");
        }
        run
    };

    // THE RUN'S SCRATCH TARGET (backlog 4e17c49d): a green run's
    // worktree target is freed here, at the one moment something knows
    // the run is finished with it, and what was freed — or why it was
    // kept — rides the packet. Before the agent_runs record, because a
    // refusal there must not strand ~20 GB on the scratch; and never
    // fatal, because the handback is the deliverable
    // ([`crate::scratch_target`] has the measurement and the guards).
    if let Some(scratch) = scratch {
        let (run_v, scratch_v) = (run.clone(), scratch.clone());
        let (said, record) = tokio::task::spawn_blocking(move || {
            crate::scratch_target::settle(&run_v, &scratch_v, now)
        })
        .await
        .context("the scratch-target pass did not finish")?;
        eprintln!("boss dispatch: run {short} {said}");
        // `None`: the gate's waiter freed it at the green (a3355e14),
        // and its record — the bytes — is the one to keep.
        if let Some(record) = record
            && let Err(e) = api_at(
                Method::PATCH,
                format!("/api/jobs/{run_id}/metadata"),
                Some(json!({ "scratch_target": record })),
            )
            .await
        {
            eprintln!(
                "boss dispatch: WARNING — run {short}'s scratch_target could not be recorded on \
                 the packet ({e:#}); the line above is the only copy"
            );
        }
        // THE RUN'S WORKTREE (backlog f8d2bffc, design 777016f1 car 1):
        // a departed run releases the tree its record names, after its
        // target (whose build lock the release also asks), and the
        // release — or why it kept, or the refusal — rides the run.
        // Never fatal, like the target: the handback is the deliverable.
        let (run_v, root) = (run.clone(), scratch.root.clone());
        let (said, record) = tokio::task::spawn_blocking(move || {
            crate::worktree_release::settle(&run_v, &root, now)
        })
        .await
        .context("the worktree release did not finish")?;
        eprintln!("boss dispatch: run {short} {said}");
        if let Some(record) = record
            && let Err(e) = api_at(
                Method::PATCH,
                format!("/api/jobs/{run_id}/metadata"),
                Some(json!({ crate::worktree_release::KEY: record })),
            )
            .await
        {
            eprintln!(
                "boss dispatch: WARNING — run {short}'s {} could not be recorded on the packet \
                 ({e:#}); the line above is the only copy",
                crate::worktree_release::KEY
            );
        }
    }

    // THE WORK PROFILE (backlog 2f23f4c6): where a metered run's tool
    // time and context went, held beside its record for the IT retro.
    // Telemetry, so it is written before the terminal check — a
    // profile needs no outcome — and never fatal: losing it costs the
    // measurement, and the line says so rather than going quiet.
    if let Some(m) = &report.meter {
        let body = serde_json::to_value(&m.profile).context("the work profile serializes")?;
        match api_at(
            Method::PUT,
            format!("/api/agent-runs/{run_id}/profile"),
            Some(body),
        )
        .await
        {
            Ok(_) => eprintln!("{}", profile_line(short, &m.profile)),
            Err(e) => eprintln!(
                "boss dispatch: WARNING — run {short}'s work profile was not recorded ({e:#}); \
                 {}",
                profile_line(short, &m.profile)
            ),
        }
    }

    // THE FINISH RECORD: what the run cost and how it went, where the
    // claim door reads it. The outcome is the terminal the run
    // reached; a run that has reached none is not POSTED, because the
    // row is insert-once and the guess would stick (backlog 8f1de7bf).
    // Its record is STORED on the packet instead, without the outcome,
    // and the landing rule posts it when the green opens `reported`
    // (backlog bb32b2a0) — until then a pre-green report left no cost
    // row at all, and the budget gate under-counted every such run. It
    // was stored with the report above, in the same write.
    let actor_id = match early_actor {
        Some(actor) => actor?,
        None => resolve_actor().await?,
    };
    let Some(outcome) = run_outcome(&run) else {
        if let Some(e) = unstored {
            return Err(e.context(format!(
                "run {short}'s finish record could not be built, so the landing will post no \
                 cost row; the report itself is on the packet"
            )));
        }
        // The door that ends a run by hand is no answer to a reviewer
        // whose worker may still be running: its retry is.
        if let Some(e) = unended {
            return Err(e);
        }
        // A run waiting on its gate's verdict was already told so above;
        // the door that ends a run by hand is not its door.
        if !awaiting_verdict(&run) {
            eprintln!("{}", no_terminal_line(short));
        }
        return Ok(());
    };
    let record = run_record(&run, &actor_id, report, now, Some(outcome))?;
    let out = api_at(Method::POST, "/api/agent-runs".to_string(), Some(record))
        .await
        .with_context(|| format!("recording run {short} in agent_runs"))?;
    eprintln!(
        "{}",
        record_line(short, &actor_id, out.as_ref(), report).map_err(|e| anyhow::anyhow!("{e}"))?
    );
    Ok(())
}

/// What a run's work profile says, in one line: where the tool time
/// and the context went (largest share first), when the first edit
/// came, and how many searches found nothing (backlog 2f23f4c6).
pub(crate) fn profile_line(short: &str, p: &boss_jobs::agent_runs::WorkProfile) -> String {
    let whole = p.by_class.total();
    let shares = |key: fn(&boss_jobs::agent_runs::ClassTotal) -> u64, of: u64| {
        let mut named = p.by_class.named().to_vec();
        named.sort_by_key(|(_, t)| std::cmp::Reverse(key(t)));
        match of {
            0 => "none".to_string(),
            _ => named
                .iter()
                .map(|(n, t)| format!("{n} {}%", key(t) * 100 / of))
                .collect::<Vec<_>>()
                .join(", "),
        }
    };
    let edit = match p.calls_before_first_edit {
        Some(n) => format!("first edit after {n} calls"),
        None => "no edit outside its scratch directory".to_string(),
    };
    format!(
        "boss dispatch: run {short} work profile — {} tool calls; tool time {}; context {}; \
         {edit}; {} of {} searches empty",
        p.tool_calls,
        shares(|t| t.wall_ms, whole.wall_ms),
        shares(|t| t.result_bytes, whole.result_bytes),
        p.empty_searches,
        p.searches,
    )
}

/// `boss dispatch --report <run> …` — the handback, by whichever hand
/// read it. `now` is the finish instant the record carries, read once
/// at the CLI boundary like every verb's.
pub async fn report(
    run_ref: String,
    summary: String,
    spend_usd: Option<f64>,
    tokens: Option<String>,
    transcript: Option<std::path::PathBuf>,
    // A tenant run's receipt (6a34e9bc), read from the check output file
    // at the CLI boundary.
    tenant: Option<TenantReceipt>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<()> {
    if summary.trim().is_empty() {
        bail!("--summary is the report; it cannot be blank");
    }
    if let Some(d) = spend_usd
        && !(d.is_finite() && d >= 0.0)
    {
        bail!("--spend-usd must be a non-negative number of dollars, got {d}");
    }
    let tokens = tokens
        .as_deref()
        .map(parse_tokens)
        .transpose()
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let base = crate::sor_client::resolve_jobs_base(None)?;
    let actor = crate::identity::sign(&reqwest::Method::POST, "/api/jobs")?;
    let http = crate::sor_client::machine_client()?;
    // METER THE RUN (backlog e6b2066f): its transcript's four counts
    // are what it consumed, and they supersede a typed count. Read here,
    // at the CLI boundary, because it is filesystem I/O. The week only
    // prunes the scan — the run-id phrase is what picks the transcript —
    // and a report arrives within hours of its run.
    let run_id = crate::job::fetch_and_resolve(&http, &run_ref).await?;
    let week = std::time::Duration::from_secs(7 * 24 * 3600);
    let since = std::time::SystemTime::now()
        .checked_sub(week)
        .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
    // WHERE TO LOOK (backlog 2f7b8c00): the run's own agent names its
    // harness, and the harness's file names its transcript layout; a
    // launched run's receipt names the file outright. Every miss is a
    // sentence, and the report goes on unmetered saying it.
    let (recorded, layout) = transcript_source_at(&http, &base, &actor, &run_id, &|name| {
        std::env::var_os(name)
    })
    .await;
    // WHICH TURNS (backlog 4f74727b): only the run's own slice of the
    // file, bounded by its start and the reports already metered from
    // the same file — one agent can run a batch of runs into one
    // transcript, and each report used to count it from line 1.
    let located = crate::transcript_usage::locate(
        transcript.as_deref(),
        recorded.as_deref(),
        layout.as_ref().map_err(String::as_str),
        &run_id,
        since,
    );
    let metered = match located {
        Err(why) => Err(why),
        Ok(path) => match transcript_slice_at(&http, &base, &actor, &run_id, &path, now).await {
            Err(e) => Err(format!(
                "the part of {} that is this run's could not be bounded ({e:#}), and counting \
                 the whole file would record another run's turns as this one's",
                path.display()
            )),
            Ok(slice) => crate::transcript_usage::meter(&path, &run_id, &slice),
        },
    };
    let meter = match metered {
        Ok(m) => {
            let u = m.usage;
            eprintln!(
                "boss dispatch: metered run {} from {} (lines {} to {}, after {} by {}, until \
                 {} by {}{}): model {}, {} turns, {} in / {} cache write / {} cache read / {} out \
                 = {} processed (final context {}{})",
                &run_id[..8.min(run_id.len())],
                m.path.display(),
                m.slice
                    .first_line
                    .map_or("-".to_string(), |n| n.to_string()),
                m.slice.last_line.map_or("-".to_string(), |n| n.to_string()),
                m.slice
                    .after
                    .map_or("the file's start".to_string(), |t| t.to_rfc3339()),
                m.slice.after_by.as_deref().unwrap_or("nothing"),
                m.slice
                    .until
                    .map_or("the file's end".to_string(), |t| t.to_rfc3339()),
                m.slice.until_by.as_deref().unwrap_or("nothing"),
                m.slice
                    .zero_reason
                    .as_deref()
                    .map_or(String::new(), |why| format!("; ZERO — {why}")),
                m.models
                    .recorded()
                    .unwrap_or_else(|| "unnamed by the transcript".to_string()),
                u.turns,
                u.input,
                u.cache_write,
                u.cache_read,
                u.output,
                u.total(),
                u.final_context,
                match tokens {
                    Some(t) => format!("; the typed --tokens {} is kept beside it", t.total()),
                    None => String::new(),
                },
            );
            Some(m)
        }
        // A named transcript that cannot be read is the caller's error;
        // a search that found none is a fact about this box, and the
        // report goes on with what it was given.
        Err(why) if transcript.is_some() => bail!("{why}"),
        Err(why) => {
            eprintln!("boss dispatch: not metered — {why}");
            None
        }
    };
    // Where this box keeps worktree targets, and which worktree has
    // which branch — read here, at the boundary, like the transcript.
    let scratch = tokio::task::spawn_blocking(crate::scratch_target::Scratch::from_env)
        .await
        .context("reading the worktree list")?;
    report_with_receipt_at(
        &http,
        &base,
        &run_id,
        &Report {
            summary,
            spend_usd,
            tokens,
            meter,
        },
        tenant.as_ref(),
        Some(&scratch),
        &crate::dispatch_worker::Published,
        &actor,
        now,
    )
    .await?;
    // Normally already retired at the hand-off to the gate (backlog
    // 0c55e31d); the controller answers its recorded ending again, so
    // this copies the same receipt. A run no gate took retires here.
    crate::dispatch_worker::retire_at(
        &crate::dispatch_worker::Published,
        &http,
        &base,
        &run_id,
        &actor,
    )
    .await?;
    Ok(())
}

pub async fn run(
    packet_ref: String,
    step: Option<String>,
    model: Option<String>,
    budget: Option<f64>,
    effort: Option<String>,
    force: bool,
    // `--force-standard`'s why (backlog 90bff1f3), already read from
    // `--why` or `--why-file`.
    force_standard: Option<String>,
    // `--launch`: start the harness the step's model names, in the
    // directory given, and stay until it ends (`crate::dispatch_launch`).
    launch: Option<crate::dispatch_launch::Request>,
    resume_recovery: bool,
    // `--qualify`: `packet_ref` is a landed car, and the packet handed
    // out is its qualification's (`crate::qualification`).
    qualify: bool,
) -> Result<()> {
    let base = crate::sor_client::resolve_jobs_base(None)?;
    let repo = crate::brief::repo_root()?;
    // Named before any read: a run signs as the actor running the
    // verb, and an unnamed dispatch would file the run under nobody.
    let actor = crate::identity::sign(&reqwest::Method::POST, "/api/jobs")?;
    let owner = crate::owner::for_filing_at(&base).await;
    let host = crate::prove::host();
    let over = Overrides {
        model,
        budget_usd: budget,
        effort,
        resume_recovery,
    };
    if let Some(b) = over.budget_usd
        && !(b.is_finite() && b > 0.0)
    {
        bail!("--budget must be a positive number of dollars, got {b}");
    }
    if launch.is_some() {
        crate::dispatch_launch::roster_is_mains(&repo)
            .map_err(|e| anyhow::anyhow!("boss dispatch --launch: {e}"))?;
    }
    let http = crate::sor_client::machine_client()?;
    let (packet_ref, step) = if qualify {
        // Asked before the packet is filed, not only before the claim: a
        // prompt with nowhere to go would leave an open qualification.
        if let Some(why) = discarded_stdout_refusal() {
            bail!("{why}");
        }
        // Resolved as `boss prove` resolves it: a branch names a car here,
        // never the gate-run that carries the same branch.
        let cars = crate::sor_client::all_cars_at(&http, &base).await?;
        let car = crate::prove::find_car(&cars, &packet_ref, crate::prove::Eligible::Live)?
            .get("id")
            .and_then(Value::as_str)
            .context("the car has no id")?
            .to_string();
        let wire = crate::steps::Wire::at(base.clone(), crate::identity::caller())?;
        let carries = |merge_ref: &str, commit: &str| carries(&repo, merge_ref, commit);
        let opened = crate::qualification::open(&wire, &car, &actor, &owner, carries).await?;
        // Said before the dispatch that may refuse (builder rule 21.7):
        // the next `--qualify` finds this packet and takes it up.
        eprintln!(
            "boss dispatch: qualification packet {} {} for car {car}; if no run is handed out \
             below, it stands open and the same command takes it up again",
            opened.id,
            if opened.filed {
                "filed"
            } else {
                "was already open"
            }
        );
        let step = crate::qualification::STEP.to_string();
        (opened.id, Some(step))
    } else {
        (packet_ref, step)
    };
    let dispatched = dispatch_to(
        &http,
        &base,
        &repo,
        &packet_ref,
        step.as_deref(),
        None,
        &over,
        force,
        force_standard.as_deref(),
        &actor,
        &owner,
        &host,
        BriefSource::Rendered,
        launch.as_ref(),
    )
    .await?;
    if let (Some(plan), Some(request)) = (&dispatched.plan, &launch) {
        crate::dispatch_launch::run_at(
            &http,
            &base,
            &repo,
            &actor,
            &dispatched.run_id,
            &dispatched.prompt,
            &dispatched.settings,
            plan,
            request,
            &|name| std::env::var_os(name),
        )
        .await?;
    }
    Ok(())
}

/// Does `commit` hold `merge_ref`, as this checkout's objects answer? Only
/// git's own yes and no are answers: an object it does not have is an
/// error, never a no and never a yes.
pub(crate) fn carries(repo: &Path, merge_ref: &str, commit: &str) -> Result<bool> {
    let out = crate::git_auth::command()
        .arg("-C")
        .arg(repo)
        .args(["merge-base", "--is-ancestor", merge_ref, commit])
        .output()
        .context("asking git whether the commit holds the car's merge")?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!(
            "git cannot say whether {commit} holds {merge_ref} ({}); run `git fetch origin` and \
             ask again",
            String::from_utf8_lossy(&out.stderr).trim()
        ),
    }
}

#[cfg(test)]
mod tests {

    /// THE DISCARDED-PROMPT DOOR (backlog d268b260). `boss dispatch`
    /// claims a step and files a run, then prints the prompt ONCE.
    /// Sending stdout to /dev/null keeps the claim and the run and
    /// loses the deliverable — three times measured, five runs
    /// orphaned on the worst of them.
    #[test]
    fn only_a_provably_discarded_stdout_is_refused() {
        assert!(stdout_goes_nowhere("/dev/null"));

        // Everything else is a legitimate place for a prompt to go, and
        // refusing any of them would be worse than the defect: a pipe
        // into another program, a redirect to a file, a terminal, and
        // the harness's own capture.
        //
        // shared-tmp-ok: these are readlink TARGETS being judged as
        // strings, not paths this test creates or opens — nothing is
        // written anywhere, so there is no fixture to collide over.
        for ok in [
            "pipe:[8675309]",
            "/tmp/prompt.txt",
            "/dev/pts/3",
            "/dev/stdout",
            "socket:[4242]",
            "/home/david/prompts/prompt.txt",
            // Near misses that are not the device.
            "/dev/null.txt",
            "/dev/nullX",
            "/var/dev/null",
        ] {
            assert!(!stdout_goes_nowhere(ok), "{ok} must not be refused");
        }
    }

    /// AND IT MUST NOT FIRE HERE. The test harness captures stdout, so
    /// a check that misread its own fd would refuse every dispatch on
    /// this machine — the failure mode worse than the one it fixes.
    #[test]
    fn the_door_is_silent_when_stdout_is_not_the_null_device() {
        assert!(
            discarded_stdout_refusal().is_none(),
            "the harness's stdout is captured, never /dev/null"
        );
    }

    /// A platform without /proc answers None rather than guessing.
    /// Pinned as the reason the read is `.ok()?` and not an unwrap:
    /// the workstation is macOS and must keep dispatching.
    #[test]
    fn a_missing_proc_entry_refuses_nothing() {
        assert!(std::fs::read_link("/proc/self/fd/this-does-not-exist").is_err());
        assert!(discarded_stdout_refusal().is_none());
    }
    use super::*;
    // An EXPLICIT null says "nothing measured this"; an absent key is
    // a payload that forgot to say, and the API refuses that one.
    use boss_testing::assert_explicit_null;

    fn block() -> Settings {
        Settings {
            profile: "builder".into(),
            model: "opus-5[1m]".into(),
            budget_usd: 5.0,
            effort: "high".into(),
            executor_provenance: Default::default(),
        }
    }

    #[test]
    fn a_dispatched_run_keeps_its_requested_profile_for_a_harness_adapter() {
        let settings = block();
        let body = run_body(
            "packet",
            "Title",
            "build",
            "agent-codex",
            &settings,
            "host",
            "Brief",
            "owner",
        );
        assert_eq!(body["metadata"]["profile"], settings.profile);
    }

    fn step(slug: &str, status: &str, metadata: Value) -> Value {
        json!({
            "id": format!("{slug}-id"),
            "spec_slug": slug,
            "status": status,
            "title": slug,
            "metadata": metadata,
        })
    }

    /// THE EDGE AND THE RULE THAT FOLLOWS IT (backlog dd6d44b7). The
    /// key `boss dispatch` writes onto the claimed step and the `link`
    /// the delivery rule reads are one fact in two files — a Rust
    /// const and a TOML rule row, which cannot be collapsed because a
    /// registry row is data — so CLAUDE.md §9a asks for the equality
    /// test. Without it the dispatch could be renamed, every test
    /// here would pass, and every analyst run would sit at `building`
    /// until the silence clock aged it out as died, saying nothing.
    #[test]
    fn the_step_edge_is_the_link_the_delivery_rule_follows() {
        assert_eq!(
            executing_run_patch("5b1d2c3e-0000-4000-8000-000000000001"),
            json!({ crate::gate::AGENT_RUN_KEY: "5b1d2c3e-0000-4000-8000-000000000001" }),
            "the same key the gate stamps on a gate-run"
        );

        let rule = boss_testing::repo_root()
            .join("infra/dispatcher/rules/agent-run-delivers-when-its-step-is-done.toml");
        let text = std::fs::read_to_string(&rule)
            .unwrap_or_else(|e| panic!("read {}: {e}", rule.display()));
        let row: toml::Value = toml::from_str(&text).expect("the rule file parses");
        let args = row["rule"][0]["do"][0]["args"]
            .as_table()
            .expect("the rule's do carries args");
        // The args are expressions, so a string literal is quoted
        // inside the TOML string — `"\"agent_run\""`. Built from the
        // CONST, not spelled out (backlog 1783c6dd): the rule file is
        // DATA and does not move when the const is renamed, so a pin
        // against a literal would keep agreeing with a rule that
        // follows a key nothing writes any more.
        assert_eq!(
            args["link"].as_str(),
            Some(format!("\"{}\"", crate::gate::AGENT_RUN_KEY).as_str()),
            "the rule follows the key dispatch writes"
        );
        assert_eq!(
            args["link_from"].as_str(),
            Some("\"step\""),
            "off the COMPLETING STEP — one packet hosts a run per step"
        );
        assert_eq!(args["steps"].as_str(), Some("\"building\""));
    }
    #[test]
    fn the_block_is_read_off_the_packets_projection_or_the_rows_step() {
        let projected = step(
            "build",
            "ready",
            json!({
                "agent_profile": "builder", "agent_model": "opus-5[1m]",
                "agent_budget_usd": 5, "agent_effort": "high",
            }),
        );
        assert_eq!(block_on_step(&projected), Some(block()));
        // Half a projection is none: the four keys are written together.
        let half = step("build", "ready", json!({ "agent_profile": "builder" }));
        assert_eq!(block_on_step(&half), None);
        assert_eq!(block_on_step(&step("build", "ready", json!({}))), None);

        let row = json!({
            "kind": "backlog-item",
            "steps": [
                { "title": "triage", "kind": "task" },
                { "title": "build", "kind": "task",
                  "agent": { "profile": "builder", "model": "opus-5[1m]", "budget_usd": 5, "effort": "high" } },
            ],
        });
        assert_eq!(block_in_row(&row, "build"), Some(block()));
        assert_eq!(block_in_row(&row, "triage"), None);

        // ONE READER FOR BOTH HALVES (dacee8cc). `boss brief` asks the
        // same function, so the lane a human reads before dispatching
        // cannot differ from the lane the dispatch renders. With no row
        // in hand it answers off the step alone — which is how the
        // dispatch keeps its row read lazy — and a step with no
        // projection and no row answers nothing, which is the refusal.
        assert_eq!(settings_for(&projected, None), Some(block()));
        assert_eq!(settings_for(&projected, Some(&row)), Some(block()));
        assert_eq!(settings_for(&half, None), None);
        assert_eq!(settings_for(&half, Some(&row)), Some(block()));
        assert_eq!(
            settings_for(&step("triage", "ready", json!({})), Some(&row)),
            None
        );
    }

    /// Overrides override only what they name, and the result is held
    /// to the same bar the publish lint holds a block to.
    #[test]
    fn overrides_only_override_and_the_result_is_priced() {
        assert_eq!(resolve(block(), &Overrides::default()), Ok(block()));
        let over = Overrides {
            model: None,
            budget_usd: Some(2.0),
            effort: Some("low".into()),
            ..Overrides::default()
        };
        let got = resolve(block(), &over).unwrap();
        assert_eq!(got.model, "opus-5[1m]", "untouched");
        assert_eq!((got.budget_usd, got.effort.as_str()), (2.0, "low"));

        let unpriced = Overrides {
            model: Some("claude-opus-5".into()),
            ..Overrides::default()
        };
        let why = resolve(block(), &unpriced).unwrap_err();
        assert!(why.contains("not on the rate card"), "{why}");
        let bad_effort = Overrides {
            effort: Some("max".into()),
            ..Overrides::default()
        };
        assert!(
            resolve(block(), &bad_effort)
                .unwrap_err()
                .contains("low, medium, high")
        );
        let bad_budget = Overrides {
            budget_usd: Some(0.0),
            ..Overrides::default()
        };
        assert!(
            resolve(block(), &bad_budget)
                .unwrap_err()
                .contains("positive")
        );
    }

    #[test]
    fn dispatch_overrides_cannot_downgrade_pinned_executor_provenance() {
        let mut declared = block();
        declared.executor_provenance =
            boss_jobs::executor_attestation::ExecutorProvenanceRequirement::Verified;
        let resolved = resolve(
            declared,
            &Overrides {
                model: Some("gpt-6.1-sol".into()),
                ..Overrides::default()
            },
        )
        .unwrap();
        assert_eq!(
            resolved.executor_provenance,
            boss_jobs::executor_attestation::ExecutorProvenanceRequirement::Verified
        );
    }

    /// A packet whose fix is already on main is refused BEFORE the
    /// claim, and the refusal carries the car that carried it.
    ///
    /// Measured 2026-09-19 (a7837d81): d7fef617 and f47861a5 were each
    /// dispatched to a builder at high effort ~21 h and ~19 h after a
    /// car carrying their fix had merged. Both cars named their packet
    /// correctly — the link is not the defect — and both were still
    /// `open` at `Proven in prod`, so the arrival rule that closes the
    /// item had nothing to fire on.
    /// Measured 2026-09-23 (5cb6530a): open cars fc92b86a and 807d47bb
    /// named packets 28dcc735 and 2d1d298e, and `boss dispatch` exited 0
    /// on both, because its only refusal read MERGED cars. A car exists
    /// only once a gate went green (auto-park files it on the green), so
    /// an open car naming the packet is finished work already parked or
    /// aboard, and a second run would build it again.
    #[test]
    fn a_packet_whose_fix_is_already_an_open_car_is_refused_with_the_car_named() {
        let item = "28dcc735-0000-0000-0000-000000000000";
        let in_flight_car_refusal = |item: &str, cars: &[Value]| {
            in_flight_car(item, cars).map(|car| in_flight_refusal_of(item, car))
        };
        let parked = json!({
            "id": "fc92b86a-0000-0000-0000-000000000000",
            "status": "open",
            "metadata": { "backlog_item": item, "branch": "fix/the-alias-claim" },
        });
        let why = in_flight_car_refusal(item, std::slice::from_ref(&parked)).expect("refused");
        assert!(why.contains("fc92b86a"), "{why}");
        assert!(why.contains("fix/the-alias-claim"), "{why}");
        assert!(why.contains("--force"), "{why}");

        // A car that closed WITHOUT merging (abandoned) carries nothing.
        let abandoned = json!({
            "id": "e0000000-0000-0000-0000-000000000000",
            "status": "closed",
            "metadata": { "backlog_item": item, "branch": "fix/gave-up", "outcome": "abandoned" },
        });
        assert_eq!(in_flight_car_refusal(item, &[abandoned]), None);
        assert_eq!(in_flight_car_refusal(item, &[]), None);

        // A LANDED car is the landed-work door's, which says more (the
        // proof to run); this door stays out of its way.
        let landed = json!({
            "id": "b0000000-0000-0000-0000-000000000000",
            "status": "open",
            "metadata": { "backlog_item": item, "branch": "fix/landed", "merged": "true" },
        });
        assert_eq!(in_flight_car_refusal(item, &[landed]), None);

        // THE CONTROL LEG, as for the landed door: a row naming another
        // packet narrows nothing, even when the server ignored `metadata=`.
        let other = json!({
            "id": "d0000000-0000-0000-0000-000000000000",
            "status": "open",
            "metadata": { "backlog_item": "aaaaaaaa-0000-0000-0000-000000000000", "branch": "fix/someone-elses" },
        });
        assert_eq!(in_flight_car_refusal(item, &[other]), None);
    }

    #[test]
    fn an_unheld_dfde_shaped_car_with_changes_at_current_head_is_owed_repair() {
        let car = json!({"id":"dfde3c81-63ce-42b4-ace7-8101937bda98","kind":"ship-a-change",
            "metadata":{"branch":"fix/one-clock-for-the-membership-fold-window","agent_run":"builder"},
            "steps":[{"id":"review","spec_slug":"review","status":"ready","metadata":{"agent_run":"reviewer"}}]});
        let run = json!({"id":"reviewer","kind":"agent-run","metadata":{
            "packet":car["id"],"step":"review","review":crate::review_verdict::review_record(
            &car,&"1".repeat(40),"changes","actual unheld review asks for repair","t")}});
        let answer = repair_owed_at_head(&car, &run, &"1".repeat(40));
        assert!(
            answer.is_ok(),
            "CHANGES on the current forge head needs no review binding: {answer:?}"
        );
    }

    #[tokio::test]
    async fn repair_reads_the_current_forge_head_not_operator_evidence_or_gated_head() {
        let h1 = "1".repeat(40);
        for scenario in [
            "current",
            "stale",
            "dark",
            "moved",
            "malformed",
            "release",
            "held",
            "held-dark",
        ] {
            let mut car = json!({"id":"dfde","kind":"ship-a-change","status":"open",
                "metadata":{"branch":"fix/dfde","agent_run":"builder","sha":"2".repeat(40)},
                "steps":[{"id":"review","spec_slug":"review","status":"ready",
                    "metadata":{"agent_run":"reviewer","hold_placed_at_head":"2".repeat(40)}}]});
            if scenario.starts_with("held") {
                car["steps"][0]["metadata"]["hold"] = json!("gate-held review");
                car["steps"][0]["metadata"]["hold_sha"] = json!(h1);
            }
            let verdict = if scenario == "release" {
                "release"
            } else {
                "changes"
            };
            let run = json!({"id":"reviewer","kind":"agent-run","opened_at":"2026-10-29T12:00:00Z",
                "metadata":{"packet":"dfde","step":"review","review":crate::review_verdict::review_record(
                    &car,&h1,verdict,"dfde combined-tree repair","t")}});
            let calls = std::cell::Cell::new(0);
            let answer = read_repair(
                "dfde",
                |path| {
                    std::future::ready(Ok(Some(if path == "/api/jobs/dfde" {
                        car.clone()
                    } else if path == review_runs_query("dfde") {
                        json!({"data":[run.clone()],"total":1})
                    } else {
                        run.clone()
                    })))
                },
                |_| {
                    calls.set(calls.get() + 1);
                    match scenario {
                        "release" => panic!("non-CHANGES must be rejected before forge lookup"),
                        "dark" | "held-dark" => bail!("forge unread"),
                        "stale" | "held" => Ok("2".repeat(40)),
                        "malformed" => Ok("z".repeat(40)),
                        "moved" if calls.get() == 2 => Ok("2".repeat(40)),
                        _ => Ok(h1.clone()),
                    }
                },
            )
            .await;
            match (scenario, answer) {
                ("current", RepairRead::Owed(repair)) => assert_eq!(repair.head, h1),
                ("held", RepairRead::Owed(repair)) => {
                    assert_eq!(repair.head, h1);
                    assert_eq!(repair.continuation_head, Some("2".repeat(40)));
                    assert_eq!(
                        calls.get(),
                        2,
                        "the bound judgement keeps H1; continuation observes H2"
                    );
                }
                ("stale" | "release", RepairRead::NotOwed(_)) => {}
                ("dark" | "held-dark" | "moved" | "malformed", RepairRead::Unread(_)) => {}
                (scenario, other) => panic!("{scenario}: {other:?}"),
            }
        }
    }

    /// A CAR WHOSE REVIEW ASKED FOR CHANGES IS OWED A REPAIR, NOT A
    /// REFUSAL (backlog 99b7ae76). Measured 2026-10-16: car ff1b7a35 stood
    /// held at the dock, its adversarial review run fae63341 recorded
    /// `changes` (B1, a ref-lock race), and `boss dispatch 62ebae10`
    /// refused with "let that car land" — a car that cannot land without
    /// the repair. The judgement reads the same record the yard's held-car
    /// row reads: the run the review step was dispatched to, and the head
    /// the hold was placed at. Every other shape stays a refusal, each
    /// naming the fact that failed.
    #[test]
    fn a_held_car_whose_review_asked_for_changes_at_its_head_is_owed_a_repair() {
        const CAR: &str = "ff1b7a35-0000-4000-8000-000000000000";
        const BUILDER: &str = "2f8f0316-0000-4000-8000-000000000000";
        const REVIEWER: &str = "fae63341-0000-4000-8000-000000000000";
        let (h1, h2) = ("1".repeat(40), "2".repeat(40));
        let car = |status: &str, review_md: Value| {
            json!({
                "id": CAR, "kind": "ship-a-change", "status": "open",
                "metadata": { "backlog_item": "62ebae10-0000-4000-8000-000000000000",
                              "branch": "fix/the-launch-base", "agent_run": BUILDER },
                "steps": [{ "id": "s-review", "spec_slug": boss_jobs::car::REVIEW_SLUG,
                            "title": boss_jobs::car::REVIEW, "status": status,
                            "metadata": review_md }],
            })
        };
        let held = car(
            "ready",
            json!({ "hold": "trust-boundary car", "hold_sha": h1, "agent_run": REVIEWER }),
        );
        let reviewer = |id: &str, verdict: &str, sha: &str| {
            json!({
                "id": id, "kind": "agent-run",
                "metadata": {
                    "packet": CAR, "step": boss_jobs::car::REVIEW_SLUG,
                    "review": crate::review_verdict::review_record(
                        &held, sha, verdict, "B1: the ref lock races the fetch", "t"),
                },
            })
        };

        assert_eq!(
            repair_owed_at_head(
                &held,
                &reviewer(REVIEWER, "changes", &h1),
                boss_jobs::car_release::hold_sha(&held).unwrap_or("")
            ),
            Ok(Repair {
                origin: RepairOrigin::Review,
                car: CAR.into(),
                branch: "fix/the-launch-base".into(),
                head: h1.clone(),
                continuation_head: None,
                review: REVIEWER.into(),
                gate_run: String::new(),
                findings: "B1: the ref lock races the fetch".into(),
            })
        );

        // afc5147c: a second CHANGES at the refreshed green is repair
        // work at H2, read through the same held-head definition as release.
        let mut refreshed = held.clone();
        let (_, patch) = crate::mutating_verb::review_hold_write(&held, "new reason", Some(&h2))
            .unwrap()
            .expect("the green refresh moves the existing hold");
        for (key, value) in patch.as_object().unwrap() {
            refreshed["steps"][0]["metadata"][key] = value.clone();
        }
        assert_eq!(
            repair_owed_at_head(
                &refreshed,
                &reviewer(REVIEWER, "changes", &h2),
                boss_jobs::car_release::hold_sha(&refreshed).unwrap_or("")
            )
            .map(|r| r.head),
            Ok(h2.clone())
        );

        let refused = |car: &Value, run: Value, want: &str| {
            let why = repair_owed_at_head(
                car,
                &run,
                boss_jobs::car_release::hold_sha(car).unwrap_or(""),
            )
            .expect_err(want);
            assert!(why.contains(want), "{want:?} in {why}");
        };
        // A release is no request for changes.
        refused(&held, reviewer(REVIEWER, "release", &h1), "\"release\"");
        // Changes asked of another head: the repair may already be in,
        // and what it owes is a review of the new head, not another build.
        refused(&held, reviewer(REVIEWER, "changes", &h2), "22222222");
        // The run read must be the one the review step names, or one
        // opened on this car's review (an earlier run carrying the newest
        // verdict, backlog 6ba6bb80) — a run saying neither is refused.
        let mut unnamed = reviewer("0ther000-0000-4000-8000-000000000000", "changes", &h1);
        unnamed["metadata"]
            .as_object_mut()
            .unwrap()
            .remove("packet");
        refused(&held, unnamed, "0ther000");
        assert_eq!(
            repair_owed_at_head(
                &held,
                &reviewer("0ther000-0000-4000-8000-000000000000", "changes", &h1),
                boss_jobs::car_release::hold_sha(&held).unwrap_or("")
            )
            .map(|r| r.review),
            Ok("0ther000-0000-4000-8000-000000000000".to_string()),
            "an earlier run opened on this car's review is judged on its own verdict"
        );
        // The builder's own run is no review.
        let by_builder = car(
            "ready",
            json!({ "hold": "x", "hold_sha": h1, "agent_run": BUILDER }),
        );
        refused(&by_builder, reviewer(BUILDER, "changes", &h1), "built");
        // A run opened on another car's review vouches for no other.
        let mut elsewhere = reviewer(REVIEWER, "changes", &h1);
        elsewhere["metadata"]["packet"] = json!("e1sewhe1-0000-4000-8000-000000000000");
        refused(&held, elsewhere.clone(), "opened on");
        // A run that is not an agent-run, and a review of another car.
        let mut not_a_run = reviewer(REVIEWER, "changes", &h1);
        not_a_run["kind"] = json!("ship-a-change");
        refused(&held, not_a_run.clone(), "not an agent-run");
        let mut of_another = reviewer(REVIEWER, "changes", &h1);
        of_another["metadata"]["review"]["car"] = json!("an0ther0-0000-4000-8000-000000000000");
        refused(&held, of_another.clone(), "an0ther0");
        // The decided-review door (80d1c8f5) stands on the same predicate
        // (`review_of_this_car`, review b01eec95 N2): each shape the repair
        // door refuses for want of a review OF THIS CAR decides nothing.
        assert!(review_already_decided(&held, &reviewer(REVIEWER, "changes", &h1)).is_some());
        for (car, run) in [
            (
                &held,
                reviewer("0ther000-0000-4000-8000-000000000000", "changes", &h1),
            ),
            (&by_builder, reviewer(BUILDER, "changes", &h1)),
            (&held, elsewhere),
            (&held, not_a_run),
            (&held, of_another),
        ] {
            assert_eq!(review_already_decided(car, &run), None, "{run}");
        }
        // No reviewer yet, no head on the hold, or a car past the dock.
        refused(
            &car("ready", json!({ "hold": "x", "hold_sha": h1 })),
            reviewer(REVIEWER, "changes", &h1),
            "no reviewer",
        );
        refused(
            &car("ready", json!({ "hold": "x", "agent_run": REVIEWER })),
            reviewer(REVIEWER, "changes", &h1),
            "no readable current forge head",
        );
        // A car a release already freed (backlog 291a65bf): the release
        // patch writes `hold: null` and a `release` record, and KEEPS
        // `hold_sha`, so the review step still names a reviewer whose
        // `changes` verdict read that head. Reviewer B released at h1, a
        // later reviewer A asked for changes at h1, and `boss release
        // <car> --review B` freed it — the car is boardable, and a repair
        // pushed onto it would pull it back to gated-then-changed. The
        // refusal names the release that freed it.
        const RELEASER: &str = "b0a7d0e5-0000-4000-8000-000000000000";
        let release = json!({ "sha": h1, "review": RELEASER, "verdict": "release" });
        let dock_reads = |c: &Value| {
            crate::mutating_verb::dock(
                c,
                &h1,
                || panic!("a car carrying a review hold_sha is not judged"),
                |_, _| panic!("no replay to prove"),
            )
        };
        // A review hold CLEARED BARE — `hold` gone and NO release record,
        // which is what a bare `boss release` or a raw metadata PATCH
        // leaves (review b67deef0 F1) — is no release: the dock holds it
        // again at the same head ("cleared with no release naming a
        // review"), so the repair the `changes` verdict asked for is
        // still owed. Absence of a hold is not a release; only the
        // release record is.
        for cleared in [
            json!({ "hold": null, "hold_sha": h1, "agent_run": REVIEWER }),
            json!({ "hold_sha": h1, "agent_run": REVIEWER }),
            json!({ "hold": "  ", "hold_sha": h1, "agent_run": REVIEWER }),
        ] {
            let bare = car("ready", cleared);
            assert!(
                matches!(dock_reads(&bare), crate::mutating_verb::Dock::Hold { .. }),
                "the dock holds a bare-cleared review hold again"
            );
            assert_eq!(
                repair_owed_at_head(
                    &bare,
                    &reviewer(REVIEWER, "changes", &h1),
                    boss_jobs::car_release::hold_sha(&bare).unwrap_or("")
                )
                .map(|r| r.head)
                .as_deref(),
                Ok(h1.as_str()),
                "a bare-cleared hold is still owed its repair"
            );
        }
        // Released: `hold` null (the release patch), absent, and blank,
        // each beside the release record.
        for hold in [Some(Value::Null), None, Some(json!("  "))] {
            let mut md = json!({ "hold_sha": h1, "agent_run": REVIEWER,
                                 boss_jobs::car::RELEASE: release.clone() });
            if let Some(hold) = hold {
                md["hold"] = hold;
            }
            let freed = car("ready", md);
            let why = repair_owed_at_head(
                &freed,
                &reviewer(REVIEWER, "changes", &h1),
                boss_jobs::car_release::hold_sha(&freed).unwrap_or(""),
            )
            .expect_err("a released car is owed no repair");
            assert!(why.contains("carries no hold"), "{why}");
            assert!(
                why.contains("b0a7d0e5"),
                "names the release's review: {why}"
            );
            assert!(why.contains("11111111"), "names the release's head: {why}");
            // The dock agrees: it checks that release, and holds nothing.
            assert!(
                matches!(dock_reads(&freed), crate::mutating_verb::Dock::Check { .. }),
                "the dock boards a released car on its release"
            );
        }
        refused(
            &car(
                "completed",
                json!({ "hold_sha": h1, "agent_run": REVIEWER }),
            ),
            reviewer(REVIEWER, "changes", &h1),
            "completed",
        );
    }

    /// Measured 2026-10-20 on car b16e373d (backlog 22524c6e): review
    /// 8c30cbc7 asked for changes at bef7b048f, the repair was re-gated
    /// green at 100e96327 and the auto-park handler copied that receipt
    /// onto the car as `regate_receipt` — but the re-gate carried no bound
    /// hold, so `hold_sha` stayed at the reviewed head and three builder
    /// runs were admitted as REPAIR on a car that owed a review.
    ///
    /// ONE DEFINITION OF THE HELD HEAD (review 13ae3d1d B1). Since
    /// 6b12a70f every green refresh of a car held for review carries the
    /// hold to the green's head (`car::hold_follows_head`, asked by the
    /// auto-park refresh, `boss rerail --finish` and, since 34d62912,
    /// `boss park`; the dock's
    /// `review_hold_write` since afc5147c), so the hold head the repair
    /// door already compares IS the head the repair went green at. A
    /// second reading off `regate_receipt` could only disagree with it,
    /// and did: a green receipt older than the head the review read —
    /// the dock replaying the car to H2 and holding it there, its re-gate
    /// red — refused the repair that review owed.
    #[test]
    fn a_car_whose_repair_is_regated_green_owes_a_review_not_a_repair() {
        const CAR: &str = "b16e373d-0000-4000-8000-000000000000";
        const REVIEWER: &str = "8c30cbc7-0000-4000-8000-000000000000";
        let (h1, h2) = ("1".repeat(40), "2".repeat(40));
        let car = |hold_at: &str, regate: Option<Value>| {
            let mut c = json!({
                "id": CAR, "kind": "ship-a-change", "status": "open",
                "metadata": { "branch": "fix/browser-observation-trusted-sites" },
                "steps": [{ "id": "s-review", "spec_slug": boss_jobs::car::REVIEW_SLUG,
                            "title": boss_jobs::car::REVIEW, "status": "ready",
                            "metadata": { "hold": "trust-boundary car", "hold_sha": hold_at,
                                          "agent_run": REVIEWER } }],
            });
            if let Some(r) = regate {
                c["metadata"]["regate_receipt"] = r;
            }
            c
        };
        let changes_at = |c: &Value, head: &str| {
            json!({
                "id": REVIEWER, "kind": "agent-run",
                "metadata": {
                    "packet": CAR, "step": boss_jobs::car::REVIEW_SLUG,
                    "review": crate::review_verdict::review_record(
                        c, head, "changes", "B1: trusts any site", "t"),
                },
            })
        };
        let receipt = |verdict: &str, head: &str| json!({ "verdict": verdict, "head": head, "mode": "full", "fails": [] });

        // The measured case, written by the refresh writer itself: CHANGES
        // at H1, then the repair's green at H2 refreshes the car in place
        // — the receipt on the car, the hold carried to H2 on its review
        // step. What it owes is a review, and the refusal says which.
        let reviewed_at_h1 = car(&h1, None);
        let review = changes_at(&reviewed_at_h1, &h1);
        let mut refreshed = car(&h1, Some(receipt("green", &h2)));
        let moved = boss_jobs::car::hold_follows_head(&refreshed["steps"][0]["metadata"], &h2)
            .expect("a green refresh carries a live review hold to its head");
        for (k, v) in moved.as_object().expect("a merge body") {
            refreshed["steps"][0]["metadata"][k] = v.clone();
        }
        let why = repair_owed(&refreshed, &review).expect_err("a review is owed");
        for (want, what) in [
            ("8c30cbc7", "the review"),
            ("11111111", "the head it read"),
            ("22222222", "the green head the hold now names"),
            ("b16e373d", "the car"),
        ] {
            assert!(why.contains(want), "names {what}: {why}");
        }
        // The command carries the FULL car id (review 2a262e27 B1): `boss
        // dispatch` resolves a prefix only among the newest 500 open and
        // 5000 closed packets, and a car that owes a review is held at the
        // dock — old by construction — so a printed prefix answered "no job
        // matches" on the car this door was measured on. The short form is
        // for reading, as in release_first (backlog 0a76509e).
        let owed = format!("boss dispatch {CAR} --step review");
        assert_eq!(
            why.lines().last().map(str::trim),
            Some(owed.as_str()),
            "the owed act, alone on the last line, to copy: {why}"
        );
        // …and the in-flight door that says it keeps the command on a
        // line of its own (review 13ae3d1d N4), not ended with prose.
        let said = in_flight_door(
            "22524c6e-c769-4d16-bc6f-6d0898446b72",
            Some((refreshed.clone(), RepairRead::NotOwed(why))),
            false,
        )
        .expect_err("refused unforced");
        assert!(
            said.lines().any(|l| l.trim() == owed),
            "the command stands alone on its line: {said}"
        );
    }

    /// Review 13ae3d1d B1, the case the car's first head got wrong: a
    /// green `regate_receipt` OLDER than the head a CHANGES review read
    /// is no repair of it, so the repair stays owed.
    #[test]
    fn a_green_receipt_older_than_the_reviewed_head_is_no_repair_of_it() {
        const CAR: &str = "b16e373d-0000-4000-8000-000000000000";
        const REVIEWER: &str = "8c30cbc7-0000-4000-8000-000000000000";
        let (h1, h2) = ("1".repeat(40), "2".repeat(40));
        let car = |hold_at: &str, regate: Option<Value>| {
            let mut c = json!({
                "id": CAR, "kind": "ship-a-change", "status": "open",
                "metadata": { "branch": "fix/browser-observation-trusted-sites" },
                "steps": [{ "id": "s-review", "spec_slug": boss_jobs::car::REVIEW_SLUG,
                            "title": boss_jobs::car::REVIEW, "status": "ready",
                            "metadata": { "hold": "trust-boundary car", "hold_sha": hold_at,
                                          "agent_run": REVIEWER } }],
            });
            if let Some(r) = regate {
                c["metadata"]["regate_receipt"] = r;
            }
            c
        };
        let changes_at = |c: &Value, head: &str| {
            json!({
                "id": REVIEWER, "kind": "agent-run",
                "metadata": {
                    "packet": CAR, "step": boss_jobs::car::REVIEW_SLUG,
                    "review": crate::review_verdict::review_record(
                        c, head, "changes", "B1: trusts any site", "t"),
                },
            })
        };
        let receipt = |verdict: &str, head: &str| json!({ "verdict": verdict, "head": head, "mode": "full", "fails": [] });

        // B1: the dock replayed the car to H2 and held it there; the H2
        // re-gate went red, so the green receipt still names H1; the review
        // read H2 and asked for changes. The repair is owed — in either
        // stored shape of the older green receipt.
        for older_green in [
            Value::String(receipt("green", &h1).to_string()),
            receipt("green", &h1),
        ] {
            let c = car(&h2, Some(older_green));
            assert_eq!(
                repair_owed(&c, &changes_at(&c, &h2)).map(|r| r.head),
                Ok(h2.clone()),
                "a green older than the review is no repair of it"
            );
        }
        // The receipt alone decides nothing: with the hold at the reviewed
        // head, every receipt answers as no receipt does.
        for regate in [
            None,
            Some(receipt("green", &h1)),
            Some(receipt("red", &h2)),
            Some(receipt("green", &h2)),
        ] {
            let c = car(&h1, regate);
            assert_eq!(
                repair_owed(&c, &changes_at(&c, &h1)).map(|r| r.head),
                Ok(h1.clone())
            );
        }
    }

    #[test]
    fn a_packet_whose_car_already_landed_is_refused_with_the_car_named() {
        let item = "f47861a5-2a86-4b8e-bb01-6491377b9499";
        let landed = json!({
            "id": "b8c4267f-0000-0000-0000-000000000000",
            "status": "open",
            "metadata": {
                "backlog_item": item,
                "branch": "fix/an-answered-ops-request-records-its-exit",
                "merged": "true",
                "merge_ref": "60d95aadf8bb",
            },
        });
        let why =
            landed_work_refusal(item, std::slice::from_ref(&landed), "`build`").expect("refused");
        assert!(
            why.contains("fix/an-answered-ops-request-records-its-exit"),
            "{why}"
        );
        assert!(why.contains("60d95aadf8bb"), "{why}");
        assert!(why.contains("b8c4267f"), "{why}");
        // Both repairs named: prove the car, or close the packet.
        assert!(why.contains("boss prove"), "{why}");
        assert!(why.contains("--force"), "{why}");

        // A car that has not merged is not LANDED work, so this door
        // does not refuse it; the in-flight door does (5cb6530a, below).
        let building = json!({
            "id": "c0000000-0000-0000-0000-000000000000",
            "status": "open",
            "metadata": { "backlog_item": item, "branch": "fix/in-flight" },
        });
        assert_eq!(landed_work_refusal(item, &[building], "`build`"), None);
        assert_eq!(landed_work_refusal(item, &[], "`build`"), None);

        // THE CONTROL LEG. A server that ignored `metadata=` would
        // answer the unfiltered page, and every dispatch would be
        // refused by the newest landed car of some OTHER packet. The
        // claim is re-read off each row here, so a page that was never
        // narrowed narrows nothing.
        let other = json!({
            "id": "d0000000-0000-0000-0000-000000000000",
            "status": "closed",
            "metadata": {
                "backlog_item": "aaaaaaaa-0000-0000-0000-000000000000",
                "branch": "fix/someone-elses", "outcome": "merged",
            },
        });
        assert_eq!(
            landed_work_refusal(item, std::slice::from_ref(&other), "`build`"),
            None
        );
        // …and a narrowed page that DOES hold the packet still refuses.
        assert!(landed_work_refusal(item, &[other, landed.clone()], "`build`").is_some());

        // A SUPERSEDED car (backlog 0029b5a6, review B3) keeps `merged`
        // but main no longer carries its code: its item's fix is not
        // "already on main", so this door does not refuse it.
        let mut superseded = landed;
        superseded["status"] = json!("closed");
        superseded["metadata"]["outcome"] = json!("superseded");
        superseded["metadata"]["superseded"] = json!("true");
        assert_eq!(landed_work_refusal(item, &[superseded], "`build`"), None);
    }

    /// A MERGE MAIN TOOK BACK (backlog 5314fb42). The refusal reads the
    /// merge alone, so a car a later train reverted still reads as landed
    /// until someone runs `boss car unland`; `boss prove` would probe the
    /// reverted content. The refusal names the door that closes such a
    /// car through `unlanded`, which `is_landed` honours.
    #[test]
    fn the_landed_refusal_names_the_unland_door_for_a_reverted_car() {
        let item = "5314fb42-497d-4f8f-b258-41c96fd56548";
        let landed = json!({
            "id": "526974b0-0000-0000-0000-000000000000",
            "status": "open",
            "metadata": { "backlog_item": item,
                          "branch": "fix/postgres-runs-on-the-data-node",
                          "merged": "true", "merge_ref": "d6c3a70378e8" },
        });
        let why =
            landed_work_refusal(item, std::slice::from_ref(&landed), "`build`").expect("refused");
        // The whole command, --merge-ref included, is parsed by the real
        // clap tree in main.rs's the_landed_refusals_unland_repair_parses_as_printed.
        assert!(
            why.contains(
                "boss car unland 526974b0 --merge-ref d6c3a70378e8 \
                 --reverted-by <revert car|sha> --superseded-by <car>"
            ),
            "{why}"
        );
        // A merged car that recorded no merge_ref names the placeholder,
        // never `main`, which is no sha the verb can read.
        let mut unrefd = landed.clone();
        unrefd["metadata"]["merge_ref"] = Value::Null;
        let why =
            landed_work_refusal(item, std::slice::from_ref(&unrefd), "`build`").expect("refused");
        assert!(why.contains("--merge-ref <merge sha> "), "{why}");
    }

    /// A LANDED PIECE IS NOT THE LANDED FIX (backlog 390f9e55's triage
    /// named this door beside the repair door; it stays on `backlog_item`
    /// by design). A `partial_item` car is one piece of its item, so its
    /// landing says the item still owes the rest (65a753b7): refusing here
    /// would stop every multi-car plan after its first car, and
    /// `prior_work` already prints the landed piece as evidence. Only the
    /// REPAIR door reads `partial_item` ([`read_item_cars`]).
    #[test]
    fn a_landed_partial_car_is_not_the_landed_fix() {
        let item = "6bc062b1-0000-4000-8000-000000000000";
        let piece = json!({
            "id": "eed4976e-0000-4000-8000-000000000000",
            "status": "open",
            "metadata": { "partial_item": item, "branch": "feat/one-piece",
                          "merged": "true", "merge_ref": "60d95aadf8bb" },
        });
        assert!(boss_jobs::car::is_landed(&piece), "the fixture is landed");
        assert_eq!(landed_work_refusal(item, &[piece], "`build`"), None);
    }

    /// The one read behind the refusal: narrowed at the server by the
    /// containment door, with the same encoder every other `metadata=`
    /// caller uses.
    #[test]
    fn the_landed_car_read_is_narrowed_at_the_server() {
        let q = cars_for_item_query("f47861a5-2a86-4b8e-bb01-6491377b9499");
        assert!(
            q.starts_with("/api/jobs?kind=ship-a-change&metadata="),
            "{q}"
        );
        assert!(q.contains("%22backlog_item%22"), "{q}");
        assert!(q.contains("f47861a5-2a86-4b8e-bb01-6491377b9499"), "{q}");
    }

    #[test]
    fn the_refusal_names_the_fix_in_the_rows_own_syntax() {
        use crate::workflow::DriftHold;
        let why = no_block_refusal("backlog-item", "build", Some(&DriftHold::Open));
        assert!(why.contains("agent = {"), "{why}");
        assert!(
            why.contains("infra/platform/workflows/backlog-item.toml"),
            "{why}"
        );
        assert!(why.contains("boss workflow publish backlog-item"), "{why}");
    }

    /// The refusal's fix ends in the hand publish, the one door a hold
    /// does not bind (review 8d088b41 of car 052016d7, finding F4). So it
    /// names the publish ONLY when the tree's holds were read and say the
    /// kind is open: held, unreadable and not-read each name the row and
    /// no publish.
    #[test]
    fn the_refusal_names_no_publish_unless_the_kind_is_known_to_be_open() {
        use crate::workflow::DriftHold;
        let held = DriftHold::Held(
            "by default: step approve field decision declares writer signer".into(),
            "a refusal goes live at a deliberate publish".into(),
            "backlog 6c9183de".into(),
        );
        let why = no_block_refusal("ops-request", "approve", Some(&held));
        assert!(
            why.contains("infra/platform/workflows/ops-request.toml"),
            "{why}"
        );
        assert!(!why.contains("boss workflow publish"), "{why}");
        for needle in [
            "HELD",
            "declares writer signer",
            "a refusal goes live at a deliberate publish",
            "backlog 6c9183de",
        ] {
            assert!(why.contains(needle), "`{needle}` in: {why}");
        }
        let unreadable = DriftHold::Unreadable("the holds path is not a directory".into());
        for (hold, needle) in [
            (Some(&unreadable), "the holds path is not a directory"),
            (None, "was not read"),
        ] {
            let why = no_block_refusal("ops-request", "approve", hold);
            assert!(!why.contains("boss workflow publish"), "{why}");
            assert!(why.contains(needle), "`{needle}` in: {why}");
        }
    }

    /// And the refusal a dispatch actually prints ASKS THE TREE: the
    /// wording above was tested while nothing showed it was ever handed
    /// the reader's answer (review 6ff3210e, N4 — a call site passing
    /// `Open` passed every test). `no_block_refusal_in` is what the call
    /// site runs; here it is run over three planted checkouts, each with
    /// a reader of its own.
    #[test]
    fn the_refusal_a_dispatch_prints_is_worded_from_the_trees_own_reader() {
        if std::process::Command::new("python3")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipping: needs python3");
            return;
        }
        let checkout = |case: &str, reader: Option<&str>| {
            let root = boss_testing::scratch_dir(&format!("dispatch-refusal-{case}"));
            std::fs::create_dir_all(root.join("infra/gcp")).unwrap();
            if let Some(body) = reader {
                boss_testing::write_file(&root.join("infra/gcp/workflow-holds.py"), body);
            }
            // The rows the refusal names, as this tree carries them: a
            // kind with no file here is worded from its owning_team
            // (f4696e6c, review 7a7fa1c8; tested below).
            std::fs::create_dir_all(root.join("infra/platform/workflows")).unwrap();
            for kind in ["ops-request", "backlog-item"] {
                boss_testing::write_file(
                    &root.join(format!("infra/platform/workflows/{kind}.toml")),
                    &format!("kind = \"{kind}\"\n"),
                );
            }
            root
        };
        let held = checkout(
            "held",
            Some(
                "print('held\\tops-request\\tdeclared in a file\\tturns on a refusal\\tbacklog 6c9183de')\n",
            ),
        );
        let why = no_block_refusal_in(&held, "ops-request", "approve", None);
        assert!(
            why.contains("HELD") && why.contains("turns on a refusal"),
            "{why}"
        );
        assert!(!why.contains("boss workflow publish"), "{why}");
        // The same tree, a kind it does not hold: the fix is named whole.
        let why = no_block_refusal_in(&held, "backlog-item", "build", None);
        assert!(why.contains("boss workflow publish backlog-item"), "{why}");

        let broken = checkout("broken", Some("import sys\nsys.exit(3)\n"));
        let why = no_block_refusal_in(&broken, "backlog-item", "build", None);
        assert!(
            !why.contains("boss workflow publish") && why.contains("could not be read"),
            "{why}"
        );

        let bare = checkout("bare", None);
        let why = no_block_refusal_in(&bare, "backlog-item", "build", None);
        assert!(
            !why.contains("boss workflow publish") && why.contains("was not read"),
            "{why}"
        );
    }

    /// A delivered tenant's kind has no file in this tree to add a block
    /// to (backlog f4696e6c): the refusal named
    /// `infra/platform/workflows/receive-a-sponsorship.toml` and `boss
    /// workflow publish` for a row authored in david/algedonic-llc, and a
    /// nomination plus a builder run went to finding nothing here to
    /// change (run ea48b00a). Planted in the shape the tree has on main:
    /// instances.toml's [prod] names the tenant repo, the platform
    /// directory carries the platform's kinds and not the tenant's, and
    /// the holds reader holds nothing — so the old wording would have
    /// named the publish whole.
    #[test]
    fn a_kind_this_tree_does_not_author_is_refused_toward_its_tenant_repo() {
        if std::process::Command::new("python3")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipping: needs python3");
            return;
        }
        let root = boss_testing::scratch_dir("dispatch-refusal-tenant-kind");
        for dir in ["infra/gcp", "infra/platform/workflows", "infra/cluster"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        boss_testing::write_file(&root.join("infra/gcp/workflow-holds.py"), "pass\n");
        boss_testing::write_file(
            &root.join("infra/platform/workflows/backlog-item.toml"),
            "kind = \"backlog-item\"\n",
        );
        boss_testing::write_file(
            &root.join(crate::brief::INSTANCES),
            "source = \"prod\"\n\n[prod]\nnamespace = \"boss\"\ntenant_repo = \
             \"david/algedonic-llc\"\ntenant_ref = \"main\"\n\n[playground]\nnamespace = \
             \"boss-playground\"\ntenant_dir = \"examples/brewery\"\n",
        );

        // The tenant's kind: no file here, so the file is named only as
        // absent — never as the place to add the block — and the publish
        // is not named; the repo and the lane that builds in it are.
        let why = no_block_refusal_in(
            &root,
            "receive-a-sponsorship",
            "recognize",
            Some("algedonic"),
        );
        assert!(
            !why.contains("infra/platform/workflows/receive-a-sponsorship.toml)")
                && !why.contains("boss workflow publish"),
            "{why}"
        );
        for needle in [
            "step `recognize` of receive-a-sponsorship declares no agent block",
            "agent = {",
            "carries no infra/platform/workflows/receive-a-sponsorship.toml",
            "receive-a-sponsorship (owning_team algedonic) is authored outside it",
            "david/algedonic-llc ([prod] tenant_repo)",
            "infra/cluster/instances.toml",
            "metadata.tenant_repo",
            "tenant-builder",
        ] {
            assert!(why.contains(needle), "`{needle}` in: {why}");
        }
        // An instances file that cannot be read is SAID, never read as
        // naming no repo.
        let bare = boss_testing::scratch_dir("dispatch-refusal-tenant-kind-bare");
        let why = no_block_refusal_in(
            &bare,
            "receive-a-sponsorship",
            "recognize",
            Some("algedonic"),
        );
        assert!(
            why.contains("infra/cluster/instances.toml could not be read")
                && !why.contains("boss workflow publish"),
            "{why}"
        );

        // A row that was not read: its owner is SAID unknown, both homes
        // are named with their conditions, and neither the publish nor
        // the tenant-builder lane is chosen for the reader (review
        // 7a7fa1c8: an owner that was not read is said, not guessed).
        let why = no_block_refusal_in(&root, "receive-a-sponsorship", "recognize", None);
        assert!(
            !why.contains("boss workflow publish")
                && !why.contains("tenant-builder")
                && !why.contains("is authored outside it"),
            "{why}"
        );
        for needle in [
            "who authors receive-a-sponsorship cannot be told here",
            "its Workflow row was not read",
            "if it is `platform`, add",
            "infra/platform/workflows/receive-a-sponsorship.toml",
            "david/algedonic-llc ([prod] tenant_repo)",
            "metadata.tenant_repo",
        ] {
            assert!(why.contains(needle), "`{needle}` in: {why}");
        }

        // The same tree, a kind it does author: the fix is named whole,
        // as before.
        let why = no_block_refusal_in(&root, "backlog-item", "build", Some("platform"));
        assert!(
            why.contains("infra/platform/workflows/backlog-item.toml")
                && why.contains("boss workflow publish backlog-item")
                && !why.contains("tenant-builder"),
            "{why}"
        );
    }

    /// A platform kind this tree authors OUTSIDE infra/platform/workflows
    /// keeps the platform wording (review 7a7fa1c8 of car 8a15613c, F1).
    /// `repair-a-train` is written by the migration 132-repair-a-train.sql,
    /// live with owning_team `platform`, no file under
    /// infra/platform/workflows and no agent block on any of its six
    /// steps; at 9e61b8647 file absence alone sent its refusal to
    /// david/algedonic-llc and the tenant-builder lane, beside its own
    /// `(owning_team platform)`. Planted the same way as the tenant case
    /// above, so the only difference between the two is the owner.
    #[test]
    fn a_platform_kind_with_no_file_here_is_not_sent_to_the_tenant_repo() {
        if std::process::Command::new("python3")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipping: needs python3");
            return;
        }
        let root = boss_testing::scratch_dir("dispatch-refusal-platform-no-file");
        for dir in ["infra/gcp", "infra/platform/workflows", "infra/cluster"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        boss_testing::write_file(&root.join("infra/gcp/workflow-holds.py"), "pass\n");
        boss_testing::write_file(
            &root.join(crate::brief::INSTANCES),
            "source = \"prod\"\n\n[prod]\nnamespace = \"boss\"\ntenant_repo = \
             \"david/algedonic-llc\"\ntenant_ref = \"main\"\n",
        );

        let why = no_block_refusal_in(&root, "repair-a-train", "diagnose", Some("platform"));
        for absent in [
            "david/algedonic-llc",
            "tenant-builder",
            "tenant_repo",
            "authored outside it",
            "tenant repo",
        ] {
            assert!(!why.contains(absent), "`{absent}` must not be in: {why}");
        }
        for needle in [
            "step `diagnose` of repair-a-train declares no agent block",
            "agent = {",
            "in its Workflow row (infra/platform/workflows/repair-a-train.toml",
            "This checkout carries no infra/platform/workflows/repair-a-train.toml yet",
            "repair-a-train is the platform's",
        ] {
            assert!(why.contains(needle), "`{needle}` in: {why}");
        }
    }

    /// With more than one tenant repo, the refusal says which authors the
    /// kind is not recorded here rather than letting a list read as an
    /// answer (review 7a7fa1c8, F3).
    #[test]
    fn several_tenant_repos_are_named_as_not_telling_which_authors_the_kind() {
        let source = |instance: &str, repo: &str| crate::brief::TenantSource {
            instance: instance.to_string(),
            repo: repo.to_string(),
            reference: "main".to_string(),
        };
        let one = tenant_kind_refusal(
            "receive-a-sponsorship",
            "recognize",
            Some("algedonic"),
            Ok(vec![source("prod", "david/algedonic-llc")]),
        );
        assert!(!one.contains("is not recorded in this tree"), "{one}");
        let two = tenant_kind_refusal(
            "receive-a-sponsorship",
            "recognize",
            Some("algedonic"),
            Ok(vec![
                source("prod", "david/algedonic-llc"),
                source("other", "acme/tenant"),
            ]),
        );
        assert!(
            two.contains(
                "david/algedonic-llc ([prod] tenant_repo), acme/tenant ([other] tenant_repo)"
            ) && two.contains(
                "which of them authors receive-a-sponsorship is not recorded in this tree"
            ),
            "{two}"
        );
    }

    #[test]
    fn the_step_is_the_named_one_or_the_only_open_one() {
        let job = json!({
            "id": "39d0b528-ff69-4cb8-ba82-408b641da66c",
            "steps": [
                step("triage", "completed", json!({})),
                step("build", "ready", json!({})),
                step("closed", "pending", json!({})),
            ],
        });
        assert_eq!(choose_step(&job, None).unwrap()["spec_slug"], "build");
        assert_eq!(
            choose_step(&job, Some("build")).unwrap()["spec_slug"],
            "build"
        );
        let err = choose_step(&job, Some("triage")).unwrap_err();
        assert!(err.contains("`triage` is completed"), "{err}");
        assert!(
            choose_step(&job, Some("ghost"))
                .unwrap_err()
                .contains("no step `ghost`")
        );

        let two = json!({
            "id": "39d0b528-ff69-4cb8-ba82-408b641da66c",
            "steps": [step("a", "ready", json!({})), step("b", "active", json!({}))],
        });
        let err = choose_step(&two, None).unwrap_err();
        assert!(err.contains("--step") && err.contains("a, b"), "{err}");
        let none = json!({ "id": "x", "steps": [step("a", "completed", json!({}))] });
        assert!(
            choose_step(&none, None)
                .unwrap_err()
                .contains("nothing to dispatch")
        );
    }

    /// The run's body deserialises into the Job the API parses it as,
    /// carries every key the agent-run schema requires, and the brief
    /// rides it verbatim.
    #[test]
    fn the_run_body_carries_the_schemas_required_keys_and_the_brief() {
        let body = run_body(
            "39d0b528-ff69-4cb8-ba82-408b641da66c",
            "Agent controls car 2",
            "build",
            "claude@algedonic.dev",
            &block(),
            "boss-dev-0",
            "== THE PACKET ==\nverbatim",
            "emp-david",
        );
        assert_eq!(body["kind"], RUN_KIND);
        assert_eq!(body["title"], "builder run: Agent controls car 2");
        assert_eq!(body["owner_id"], "emp-david");
        let md = &body["metadata"];
        for k in ["packet", "step", "agent", "model", "budget_usd", "effort"] {
            assert!(!md[k].is_null(), "{k} is written");
        }
        assert_eq!(md["budget_usd"], 5.0);
        // Never the dispatcher's cwd (a3355e14): the only worktree the
        // run records is the one its gate stamps, carried by the green.
        assert!(md.get("worktree").is_none(), "{md}");
        assert_eq!(md["host"], "boss-dev-0");
        assert_eq!(md["brief"], "== THE PACKET ==\nverbatim");
        // The API's clock owns the date (no `opened_on` sent, so the
        // filing instant is stamped as `opened_at` — the stamp the died
        // clock rule falls back to); with it, the body is the Job the
        // create handler parses.
        assert!(body.get("opened_on").is_none());
        let mut as_handled = body.clone();
        as_handled["opened_on"] = json!("2026-09-18");
        let _: boss_core::job::Job = serde_json::from_value(as_handled).expect("parses as a Job");
    }

    #[test]
    fn briefed_keeps_the_steps_own_keys_and_the_run_section_names_the_export() {
        // Only the field, for the merge door; the status goes alone
        // (e39a9d2a), so neither write carries the step's stored keys.
        assert_eq!(briefed_writes(4242), json!({ "prompt_bytes": "4242" }));
        assert_eq!(completed(), json!({ "status": "completed" }));

        let s = run_section("5b1d2c3e-0000-4000-8000-000000000001", &block(), None);
        assert!(s.contains("export BOSS_AGENT_RUN=5b1d2c3e-0000-4000-8000-000000000001"));
        assert!(s.contains("opus-5[1m]") && s.contains("$5") && s.contains("high"));
        // The budget reaches the run as a reading, never as a stop
        // (backlog e6b2066f: budgets must not limit building).
        assert!(
            s.contains("Budget: $5 is this run's declared budget"),
            "{s}"
        );
        assert!(s.contains("not a limit"), "{s}");
        assert!(!s.contains("stop and report before"), "{s}");
    }

    /// THE CLAIM PRINTS THE MARKER THE METER CUTS ON (backlog 11a0998a):
    /// the section the prompt ends with, arriving in a transcript as the
    /// agent reads it, is read back as this run's marker and no other's —
    /// one fact in two modules, so it is pinned end to end rather than
    /// by spelling the phrase here.
    #[test]
    fn the_run_section_carries_the_marker_the_meter_reads_back() {
        const RUN: &str = "5b1d2c3e-0000-4000-8000-000000000001";
        let s = run_section(RUN, &block(), None);
        assert!(s.contains(&crate::transcript_usage::marker(RUN)), "{s}");
        let line = json!({
            "type": "user",
            "timestamp": "2026-09-28T13:00:03Z",
            "message": { "content": [{ "type": "tool_result", "content": s }] },
        })
        .to_string();
        let got = crate::transcript_usage::markers(&line);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].run, RUN);
        assert_eq!(
            got[0].at,
            "2026-09-28T13:00:03Z"
                .parse::<chrono::DateTime<chrono::Utc>>()
                .unwrap()
        );
    }

    /// EVERY RUN GETS A WORKING DIRECTORY OF ITS OWN (backlog dd747b4c).
    /// Measured 2026-09-24: page-audit runs 36f05857 and a3b88dbf were
    /// dispatched together, and neither prompt named a place for working
    /// files, so both wrote `ids.txt`, `t1..t5` and `g1..g5` at the root
    /// of the scratchpad they share with the session that launched them.
    /// The second overwrote the first between write and filing, and five
    /// backlog-items were filed under the receiving audit carrying the
    /// /it audit's content. The directory is derived from the run id, so
    /// two runs cannot be handed the same one.
    #[test]
    fn the_run_section_names_a_working_directory_derived_from_the_run_id() {
        const RUN: &str = "5b1d2c3e-0000-4000-8000-000000000001";
        const OTHER: &str = "a3b88dbf-0000-4000-8000-000000000002";
        assert_eq!(working_dir(RUN), "run-5b1d2c3e");
        assert_ne!(working_dir(RUN), working_dir(OTHER));

        let s = run_section(RUN, &block(), None);
        assert!(s.contains("Your working directory: run-5b1d2c3e/"), "{s}");
        assert!(
            s.contains("scratchpad"),
            "it says where the directory lives: {s}"
        );
        assert!(s.contains("dd747b4c"), "the line says why: {s}");
        let other = run_section(OTHER, &block(), None);
        assert!(other.contains("run-a3b88dbf/") && !other.contains("run-5b1d2c3e"));
        // The rules documents refer to it by this phrase, so the section
        // must be the thing that phrase names.
        assert!(s.contains(WORKING_DIR_REFERENCE), "{s}");
    }

    #[test]
    fn the_budget_does_not_infer_spend_without_verified_native_usage() {
        let line = budget_line(5.0);
        assert!(line.contains("declared budget"), "{line}");
        assert!(line.contains("verified native usage"), "{line}");
        assert!(line.contains("unknown"), "{line}");
        assert!(
            !line.contains("meters your run from its transcript"),
            "{line}"
        );
        assert!(line.contains("not a limit"), "{line}");
    }

    #[test]
    fn the_brief_labels_the_model_as_requested_not_observed() {
        let brief = run_section("316ba359-963e-4e91-bcac-aa88adbb23bc", &block(), None);
        assert!(brief.contains("requested model"), "{brief}");
    }

    #[test]
    fn a_printed_brief_does_not_claim_a_harness_applied_its_controls() {
        let brief = run_section("316ba359-963e-4e91-bcac-aa88adbb23bc", &block(), None);
        assert!(!brief.contains("Launched with"), "{brief}");
        assert!(!brief.contains("Launched WITHOUT"), "{brief}");
        assert!(brief.contains("Requested effort"), "{brief}");
        assert!(brief.contains("Claude Code"), "{brief}");
        assert!(brief.contains("execution receipt"), "{brief}");
    }

    /// The declared effort must reach a CONTROL (backlog e720dd00):
    /// the prompt names the agent definition that runs at it, and the
    /// name is `agent_spec`'s one mapping — not a word retyped here.
    #[test]
    fn the_run_section_names_the_definition_for_the_declared_effort() {
        for effort in boss_jobs::agent_spec::Effort::ALL {
            let settings = Settings {
                effort: effort.as_str().into(),
                ..block()
            };
            let name = boss_jobs::agent_spec::definition_name(effort.as_str());
            let s = run_section("5b1d2c3e-0000-4000-8000-000000000001", &settings, None);
            assert!(
                s.contains(&format!("subagent_type {name}")),
                "effort {} must name its definition: {s}",
                effort.as_str()
            );
            assert!(
                s.contains(&format!(
                    "{}/{name}.md",
                    boss_jobs::agent_spec::DEFINITIONS_DIR
                )),
                "{s}"
            );
            assert_eq!(subagent_type(&settings), name);
        }
    }

    /// THE LANE DECIDES THE ISOLATION (backlog 65cea113, 2026-09-23).
    /// A builder ships a car, so it needs a git tree of its own; an
    /// analyst ships none — its rules say "No worktree" — yet ran
    /// worktree-isolated anyway, because isolation was whatever the
    /// operator typed on the Agent call. Under isolation the harness
    /// refuses every heredoc and every command it cannot show stays in
    /// the tree, which the page-march pilot measured at about three
    /// times the tool calls for a read-only run. The profile's
    /// document already declares its lane; this reads it.
    #[test]
    fn the_run_section_names_the_isolation_the_profiles_lane_declares() {
        let repo = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
        assert_eq!(
            Isolation::for_profile(&repo, "builder").expect("builder"),
            Isolation::Worktree
        );
        assert_eq!(
            Isolation::for_profile(&repo, "analyst").expect("analyst"),
            Isolation::Shared
        );
        // A profile with no document is briefed in the car lane, so it
        // is isolated the way that lane is — as it was before.
        assert_eq!(
            Isolation::for_profile(&repo, "no-such-profile").expect("no document"),
            Isolation::Worktree
        );

        const RUN: &str = "5b1d2c3e-0000-4000-8000-000000000001";
        let s = run_section(RUN, &block(), Some(Isolation::Worktree));
        assert!(s.contains("Requested isolation: worktree"), "{s}");
        let s = run_section(RUN, &block(), Some(Isolation::Shared));
        assert!(s.contains("Requested isolation: shared"), "{s}");
        assert!(s.contains("65cea113"), "the line says why: {s}");
        // Unknown (a lane that would not read) names nothing, and the
        // call keeps the caller's own choice.
        let s = run_section(RUN, &block(), None);
        assert!(!s.contains("isolation"), "{s}");
    }

    #[test]
    fn a_tenant_source_builder_is_not_described_as_read_only() {
        let isolation = Isolation::for_lane(crate::brief::LANE_TENANT);
        assert_eq!(isolation, Isolation::Shared);
        let rendered = run_section("tenant-run", &block(), Some(isolation));
        assert!(
            rendered.contains("builds no source in this BOSS checkout"),
            "{rendered}"
        );
        assert!(rendered.contains("tenant repository"), "{rendered}");
        assert!(
            !rendered.contains("read-only profile builds no source"),
            "{rendered}"
        );
        assert!(
            rendered.contains("does not establish the actual harness or isolation"),
            "{rendered}"
        );
    }

    /// A session loads `.claude/agents/*.md` ONCE, at its start
    /// (backlog e1c4dc93). A definition that arrives after — the car
    /// that added them, an hourly fast-forward of the pod's checkout —
    /// is on disk and unknown to that session, so the hook would name
    /// a `subagent_type` the harness answers `Agent type 'effort-high'
    /// not found` to. Measured live 2026-09-22: that refusal is loud
    /// and immediate, so the cost is not a silent fallback but the
    /// claim and the run this door files BEFORE the Agent call dies.
    #[test]
    fn a_definition_the_session_never_loaded_is_named_before_anything_is_filed() {
        let all: Vec<String> = boss_jobs::agent_spec::Effort::ALL
            .iter()
            .map(|e| boss_jobs::agent_spec::definition_name(e.as_str()))
            .collect();
        // The whole set loaded: nothing to refuse.
        assert!(unloaded(&all, &all).is_empty());
        // A session started before the car that added them.
        assert_eq!(unloaded(&all, &[]), all);
        // One arrived since: only that one is named.
        let older: Vec<String> = all.iter().skip(1).cloned().collect();
        assert_eq!(unloaded(&all, &older), vec![all[0].clone()]);
        // A checkout WITHOUT the definitions refuses nothing — that is
        // `definition_in`'s case, and the caller's own type stands.
        assert!(unloaded(&[], &[]).is_empty());
        assert!(unloaded(&[], &all).is_empty());
        // A name the session loaded that no effort declares is not
        // this door's business.
        assert!(unloaded(&["claude".into()], &[]).is_empty());
    }

    /// `--tokens` is a total or an input,output split, and the split is
    /// the only shape the rate card can price — the record says which.
    #[test]
    fn tokens_parse_as_a_total_or_a_split_and_the_record_carries_the_shape() {
        assert_eq!(parse_tokens("761000"), Ok(Tokens::Total(761_000)));
        assert_eq!(
            parse_tokens("740_000, 21000"),
            Ok(Tokens::Split {
                input: 740_000,
                output: 21_000
            })
        );
        let why = parse_tokens("lots").unwrap_err();
        assert!(why.contains("input,output"), "{why}");
        assert!(parse_tokens("1,2,3").is_err());

        let run = json!({
            "id": "5b1d2c3e-0000-4000-8000-000000000001",
            "kind": "agent-run",
            "metadata": {
                "packet": "39d0b528-ff69-4cb8-ba82-408b641da66c", "step": "build",
                "agent": "claude@algedonic.dev", "model": "opus-5[1m]",
                "opened_at": "2026-09-18T17:00:00Z",
            },
            "steps": [
                { "spec_slug": "briefed", "status": "completed", "completed_at": "2026-09-18T17:05:00Z" },
                { "spec_slug": "reported", "status": "ready" },
            ],
        });
        let at = "2026-09-18T19:00:00Z".parse().unwrap();
        let split = Report {
            summary: "done".into(),
            spend_usd: Some(4.2),
            meter: None,
            tokens: Some(Tokens::Split {
                input: 10,
                output: 5,
            }),
        };
        let rec = run_record(&run, "agent-claude", &split, at, Some("success")).unwrap();
        assert_eq!(rec["run_id"], "5b1d2c3e-0000-4000-8000-000000000001");
        assert_eq!(
            rec["actor_id"], "agent-claude",
            "the registered id, never the login"
        );
        assert_eq!(rec["model"], "opus-5[1m]");
        assert_eq!(
            rec["started_at"], "2026-09-18T17:05:00Z",
            "the briefed stamp"
        );
        assert_eq!(rec["finished_at"], "2026-09-18T19:00:00.000Z");
        assert_eq!(rec["job_id"], "39d0b528-ff69-4cb8-ba82-408b641da66c");
        assert_eq!(
            (rec["input_tokens"].as_u64(), rec["output_tokens"].as_u64()),
            (Some(10), Some(5))
        );
        assert!(
            rec.get("total_tokens").is_none(),
            "a split states no total of its own"
        );
        assert_eq!(rec["detail"]["reported_spend_usd"], 4.2);
        // The record deserialises as the run the API parses.
        let parsed: boss_jobs::agent_runs::NewAgentRun = serde_json::from_value(rec).unwrap();
        assert!(parsed.actor_id.is_agent());

        let total = Report {
            summary: "done".into(),
            spend_usd: None,
            meter: None,
            tokens: Some(Tokens::Total(761_000)),
        };
        let rec = run_record(&run, "agent-claude", &total, at, Some("success")).unwrap();
        assert_eq!(rec["total_tokens"], 761_000);
        assert!(rec.get("input_tokens").is_none());
        // No stamp on briefed: the packet's opened_at is the start.
        let mut bare = run.clone();
        bare["steps"] = json!([{ "spec_slug": "reported", "status": "ready" }]);
        assert_eq!(
            run_record(&bare, "agent-claude", &total, at, Some("success")).unwrap()["started_at"],
            "2026-09-18T17:00:00Z"
        );

        // METERED (backlog e6b2066f): the transcript's four counts are
        // the record, and the typed harness total — the final context
        // size — rides `detail` beside them, never as them.
        let metered = Report {
            summary: "done".into(),
            spend_usd: None,
            meter: Some(crate::transcript_usage::Metered {
                path: "/work/home/.claude/projects/p/s/subagents/agent-a1.jsonl".into(),
                usage: crate::transcript_usage::Usage {
                    input: 40,
                    cache_write: 30_000,
                    cache_read: 1_470_000,
                    output: 9_000,
                    cache_write_1h: 0,
                    turns: 88,
                    final_context: 153_121,
                },
                models: crate::transcript_usage::RunModels {
                    billed: vec!["claude-opus-5-5".into()],
                    identity: Some("claude-opus-5-5[1m]".into()),
                },
                profile: boss_jobs::agent_runs::WorkProfile {
                    tool_calls: 212,
                    ..Default::default()
                },
                slice: crate::transcript_usage::Sliced {
                    after: Some("2026-09-28T09:56:30Z".parse().unwrap()),
                    after_by: Some("report of run 412cd6e5".into()),
                    until: Some("2026-09-28T09:58:31Z".parse().unwrap()),
                    until_by: Some("marker of run 5cbc1e28".into()),
                    first_line: Some(143),
                    last_line: Some(185),
                    zero_reason: None,
                },
            }),
            tokens: Some(Tokens::Total(153_746)),
        };
        let rec = run_record(&run, "agent-claude", &metered, at, Some("success")).unwrap();
        // WHICH MODEL RAN (backlog 6bb85880): the transcript's, not the
        // block's. The block's word rides `detail` beside it, so a run
        // on a model other than the one its step declared is visible.
        assert_eq!(rec["model"], "opus-5-5[1m]");
        assert_eq!(rec["detail"]["declared_model"], "opus-5[1m]");
        assert_eq!(
            rec["detail"]["metered"]["model_ids"],
            json!(["claude-opus-5-5"])
        );
        assert_eq!(
            rec["detail"]["metered"]["model_identity"],
            "claude-opus-5-5[1m]"
        );
        assert_eq!(rec["input_tokens"], 40);
        assert_eq!(rec["output_tokens"], 9_000);
        assert_eq!(rec["cache_read_tokens"], 1_470_000);
        assert_eq!(rec["cache_write_tokens"], 30_000);
        assert!(rec.get("total_tokens").is_none(), "derived by the API");
        assert_eq!(rec["detail"]["metered"]["typed_tokens"], 153_746);
        assert_eq!(rec["detail"]["metered"]["final_context_tokens"], 153_121);
        assert_eq!(rec["detail"]["metered"]["turns"], 88);
        // WHICH LINES were counted (backlog 4f74727b), so the figure can
        // be re-derived from the file rather than trusted.
        let m = &rec["detail"]["metered"];
        assert_eq!(m["after"], "2026-09-28T09:56:30+00:00");
        assert_eq!(m["after_by"], "report of run 412cd6e5");
        assert_eq!(m["until"], "2026-09-28T09:58:31+00:00");
        assert_eq!(m["until_by"], "marker of run 5cbc1e28");
        assert_eq!(
            (m["first_line"].clone(), m["last_line"].clone()),
            (json!(143), json!(185))
        );
        assert_eq!(m["zero_reason"], Value::Null);
        // The column the record always had and nobody filled (backlog
        // 2f23f4c6): the transcript counts the calls.
        assert_eq!(rec["tool_calls"], 212);
        let parsed: boss_jobs::agent_runs::NewAgentRun = serde_json::from_value(rec).unwrap();
        assert_eq!(parsed.tool_calls, 212);
        assert_eq!(parsed.tokens.total(), Some(1_509_040));
        assert_eq!(parsed.model.as_deref(), Some("opus-5-5[1m]"));
        assert_eq!(report_patch(&metered)["tokens"], 1_509_040);

        // A transcript that names no model leaves the block's word as
        // the only one there is.
        let mut silent = metered.clone();
        if let Some(m) = silent.meter.as_mut() {
            m.models = crate::transcript_usage::RunModels::default();
        }
        let rec = run_record(&run, "agent-claude", &silent, at, Some("success")).unwrap();
        assert_eq!(rec["model"], "opus-5[1m]");
    }

    /// THE CAR THE RUN PRODUCED, AND THE COUNT NOBODY TOOK — the two
    /// ways a row answered where it had nothing (backlog 65c9c05a,
    /// 2026-09-19). Measured against the live table: `branch` on 0 of
    /// 24 rows while `job_id` was on 24 of 24, and `total_tokens` a
    /// flat 0 on 13, meaning "not reported". The branch is on the
    /// evidence the landing rule stamped onto `building`; the absent
    /// count is a stated null, which the API records as NULL.
    #[test]
    fn the_record_names_the_car_and_says_null_where_no_count_was_taken() {
        let run = |building: Value| {
            json!({
                "id": "5b1d2c3e-0000-4000-8000-000000000001",
                "kind": "agent-run",
                "metadata": {
                    "packet": "39d0b528-ff69-4cb8-ba82-408b641da66c", "step": "build",
                    "agent": "claude@algedonic.dev", "model": "opus-5[1m]", "effort": "high",
                    "opened_at": "2026-09-18T17:00:00Z",
                },
                "steps": [
                    { "spec_slug": "briefed", "status": "completed", "completed_at": "2026-09-18T17:05:00Z" },
                    building,
                ],
            })
        };
        // The evidence object `jobs.complete_linked_step` writes: the
        // CLOSING packet's own metadata.branch, under the rule's
        // evidence_key.
        let landed = |key: &str, branch: &str| {
            json!({
                "spec_slug": "building", "status": "completed",
                "metadata": {
                    "result": "gated",
                    key: { "car": "e47f2238-0000-4000-8000-000000000002", "branch": branch },
                },
            })
        };
        let gated = run(landed(
            "gate_run",
            "fix/a-probe-dates-its-cutoff-from-its-own-merge",
        ));
        assert_eq!(
            run_branch(&gated).as_deref(),
            Some("fix/a-probe-dates-its-cutoff-from-its-own-merge"),
            "the gate's green is what lands the run, and it fires first"
        );
        // The arrival rule one hop later stamps the same branch under
        // `car`; a run landed by that path alone must still name it.
        let merged = run(landed(
            "car",
            "feat/the-durable-inbox-claims-from-its-station",
        ));
        assert_eq!(
            run_branch(&merged).as_deref(),
            Some("feat/the-durable-inbox-claims-from-its-station")
        );
        // A run that refused or died produced no car. `None` is the
        // honest answer, not an empty string dressed as one.
        let refused = json!({ "spec_slug": "building", "status": "completed", "metadata": { "result": "refused" } });
        assert_eq!(run_branch(&run(refused)), None);
        let blank = json!({
            "spec_slug": "building", "status": "completed",
            "metadata": { "result": "gated", "gate_run": { "branch": "" } },
        });
        assert_eq!(
            run_branch(&run(blank)),
            None,
            "an empty branch is no branch"
        );

        let at = "2026-09-18T19:00:00Z".parse().unwrap();
        let silent = Report {
            summary: "done".into(),
            spend_usd: None,
            meter: None,
            tokens: None,
        };
        let rec = run_record(&gated, "agent-claude", &silent, at, Some("success")).unwrap();
        assert_eq!(
            rec["branch"], "fix/a-probe-dates-its-cutoff-from-its-own-merge",
            "the column nothing used to fill"
        );
        assert_explicit_null!(
            rec,
            "total_tokens",
            "unknown, not zero — and a stated null, not an absent key the API would refuse"
        );
        // The API parses it as the shape that means unknown.
        let parsed: boss_jobs::agent_runs::NewAgentRun = serde_json::from_value(rec).unwrap();
        assert_eq!(parsed.tokens, boss_jobs::agent_runs::TokenUsage::Unreported);
        assert_eq!(parsed.tokens.total(), None);
        assert_eq!(
            parsed.branch.as_deref(),
            Some("fix/a-probe-dates-its-cutoff-from-its-own-merge")
        );
    }

    /// EFFORT AND OUTCOME — the two fields the record dropped (backlog
    /// 8f1de7bf, 2026-09-19). Measured against the live table that
    /// morning: 24 rows, `outcome` the literal `success` on every one
    /// and `effort` on none, so "was high effort more reliable than
    /// low" had no substrate to answer from. The effort is on the run
    /// packet this function already reads; the outcome is the terminal
    /// the run reached, read from `building.result`, never asserted.
    #[test]
    fn the_record_carries_the_effort_and_the_terminal_the_run_reached() {
        let run = |building: Value| {
            json!({
                "id": "5b1d2c3e-0000-4000-8000-000000000001",
                "kind": "agent-run",
                "metadata": {
                    "packet": "39d0b528-ff69-4cb8-ba82-408b641da66c", "step": "build",
                    "agent": "claude@algedonic.dev", "model": "opus-5[1m]", "effort": "high",
                    "opened_at": "2026-09-18T17:00:00Z",
                },
                "steps": [
                    { "spec_slug": "briefed", "status": "completed", "completed_at": "2026-09-18T17:05:00Z" },
                    building,
                ],
            })
        };
        let done = |result: &str| json!({ "spec_slug": "building", "status": "completed", "metadata": { "result": result } });
        // Every terminal the `result` fork can reach, and what each one
        // says about the run: `gated` is the green, `delivered` is a
        // run that ships no car finishing its work, `refused` is an
        // agent that stopped without doing it, `died` is the silence
        // rule's verdict — and silence is refused exactly like failure.
        for (result, outcome) in [
            ("gated", "success"),
            ("delivered", "success"),
            ("refused", "cancelled"),
            ("died", "failed"),
        ] {
            assert_eq!(run_outcome(&run(done(result))), Some(outcome), "{result}");
        }
        // No terminal reached, and a value the fork does not name:
        // neither is an outcome, and a record that cannot read one is
        // not written at all.
        let open = json!({ "spec_slug": "building", "status": "ready", "metadata": {} });
        assert_eq!(run_outcome(&run(open)), None, "building is still open");
        assert_eq!(run_outcome(&run(done("wat"))), None, "not a terminal");

        let at = "2026-09-18T19:00:00Z".parse().unwrap();
        let r = Report {
            summary: "done".into(),
            spend_usd: None,
            meter: None,
            tokens: Some(Tokens::Total(761_000)),
        };
        let rec = run_record(
            &run(done("refused")),
            "agent-claude",
            &r,
            at,
            Some("cancelled"),
        )
        .unwrap();
        assert_eq!(rec["outcome"], "cancelled", "the terminal, not a literal");
        assert_eq!(
            rec["detail"]["effort"], "high",
            "the effort the run was dispatched at, off the packet"
        );
        // And the API still parses what the record says.
        let parsed: boss_jobs::agent_runs::NewAgentRun = serde_json::from_value(rec).unwrap();
        assert_eq!(parsed.outcome, boss_jobs::agent_runs::RunOutcome::Cancelled);
    }

    /// AN ANALYST'S RUN ENDS AT ITS STEP'S RECORD (backlogs 7b5195ea,
    /// 5ad1a4ed). On 2026-11-08 an analyst run opened at an item's
    /// triage held a robots:opus slot for 28 minutes after `boss
    /// triage` recorded the route, its `building` still active, while
    /// the builder it routed to held a second. `--report` on such a run
    /// ends `building` as `delivered` — naming the claim it holds — once
    /// the step it was dispatched to reads completed, and never before:
    /// a builder's run is landed by its gate, and an unfinished step is
    /// nothing delivered.
    #[test]
    fn report_ends_an_analysts_building_only_once_its_step_is_done() {
        use boss_jobs::flow_resources::{EXIT_CLAIM_KEY, TOKEN_KEY};
        let run = |profile: &str, building: &str| {
            json!({ "id": "run-1", "kind": RUN_KIND,
                "metadata": { "profile": profile, "packet": "item-1", "step": "triage" },
                "steps": [
                    { "id": "r-building", "spec_slug": BUILDING_SLUG, "status": building,
                      "metadata": { TOKEN_KEY: { "id": "claim-1" } } },
                    { "id": "r-reported", "spec_slug": REPORTED_SLUG, "status": "pending",
                      "metadata": {} },
                ] })
        };
        let item = |triage: &str| {
            json!({ "id": "item-1", "kind": "backlog-item",
                "steps": [ { "id": "i-triage", "spec_slug": "triage", "status": triage } ] })
        };

        let (sid, patch, put) =
            analyst_delivery(&run("analyst", "active"), &item("completed")).expect("ends");
        assert_eq!(sid, "r-building");
        assert_eq!(patch["result"], "delivered");
        assert_eq!(patch["delivered"]["packet"], "item-1");
        assert_eq!(patch["delivered"]["step"], "i-triage");
        assert_eq!(
            put,
            json!({ "status": "completed", EXIT_CLAIM_KEY: "claim-1" })
        );

        for (profile, building, triage) in [
            ("analyst", "active", "active"),
            ("analyst", "completed", "completed"),
            ("builder", "active", "completed"),
            ("reviewer", "active", "completed"),
        ] {
            assert!(
                analyst_delivery(&run(profile, building), &item(triage)).is_none(),
                "{profile} building={building} triage={triage}"
            );
        }
    }

    /// A builder run whose landing rule wrote `gated` and then could not
    /// complete `building` (backlog 45a96e15): run 056cc3d1's gate went
    /// green at 05:04Z on 2026-11-09, the rule merged `result = gated`
    /// and its `gate_run` evidence, and its status PUT was refused
    /// `resource-lease-expired` (the refusal ad1c3af2 removed later that
    /// day). Nothing fires for that green again, so the run stood open.
    fn half_landed(building: &str, result: &str, gate: Option<&str>) -> Value {
        use boss_jobs::gate_handoff::EVIDENCE_ID;
        // Named as the landing rule names it (backlog 65d7de09).
        half_landed_named(building, result, gate.map(|g| json!({ EVIDENCE_ID: g })))
    }

    /// [`half_landed`] with the gate-run named under whatever keys
    /// `names` holds — the shape a rule of another version wrote.
    fn half_landed_named(building: &str, result: &str, names: Option<Value>) -> Value {
        use boss_jobs::flow_resources::TOKEN_KEY;
        let mut md = json!({ "result": result, TOKEN_KEY: { "id": "claim-1" } });
        if let Some(Value::Object(names)) = names {
            let mut evidence = json!({ "outcome": "completed",
                                       "by_rule": "agent-run-lands-on-gate-green" });
            evidence.as_object_mut().unwrap().extend(names);
            md["gate_run"] = evidence;
        }
        json!({ "id": HALF_RUN, "kind": RUN_KIND,
            "metadata": { "profile": "builder", "packet": "item-1", "step": "build" },
            "steps": [
                { "id": "r-building", "spec_slug": BUILDING_SLUG, "status": building,
                  "metadata": md },
                { "id": "r-reported", "spec_slug": REPORTED_SLUG, "status": "pending",
                  "metadata": {} },
            ] })
    }

    const HALF_RUN: &str = "056cc3d1-756d-4a1c-b683-5fdc315a497e";
    const LANDING_GATE: &str = "570e8dab-152a-4e8f-ad0a-a533b5c232b6";

    /// The gate-run as the jobs API serves it: `status`, the verdict on
    /// `record-verdict`, and the `agent_run` edge `boss gate` stamped.
    fn landing_gate_packet(kind: &str, status: &str, verdict: &str, run: &str) -> Value {
        json!({ "id": LANDING_GATE, "kind": kind, "status": status,
            "metadata": { "agent_run": run },
            "steps": [
                { "spec_slug": "launched", "status": "completed", "metadata": {} },
                { "spec_slug": "record-verdict", "status": "completed",
                  "metadata": { "verdict": verdict } },
            ] })
    }

    /// `--report` ends such a run from the gate's OWN record — read
    /// fresh, never from the step's say-so — naming the claim the step
    /// holds, and nothing else: the evidence is already on the step.
    #[test]
    fn report_ends_a_building_its_green_gate_landed_and_could_not_complete() {
        use boss_jobs::flow_resources::EXIT_CLAIM_KEY;
        let gate = landing_gate_packet("gate-run", "closed", "green", HALF_RUN);
        let (sid, put) = gated_landing(&half_landed("active", "gated", Some(LANDING_GATE)), &gate)
            .expect("the green gate proves the landing");
        assert_eq!(sid, "r-building");
        assert_eq!(
            put,
            json!({ "status": "completed", EXIT_CLAIM_KEY: "claim-1" })
        );

        for (why, run, gate) in [
            (
                "a completed building is ended already",
                half_landed("completed", "gated", Some(LANDING_GATE)),
                landing_gate_packet("gate-run", "closed", "green", HALF_RUN),
            ),
            (
                "a building aged out as died is a record a hand reconciles",
                half_landed("active", "died", Some(LANDING_GATE)),
                landing_gate_packet("gate-run", "closed", "green", HALF_RUN),
            ),
            (
                "gated with no gate named is the step's say-so alone",
                half_landed("active", "gated", None),
                landing_gate_packet("gate-run", "closed", "green", HALF_RUN),
            ),
            (
                "a gate still open has no verdict to land on",
                half_landed("active", "gated", Some(LANDING_GATE)),
                landing_gate_packet("gate-run", "open", "green", HALF_RUN),
            ),
            (
                "a red gate lands nothing",
                half_landed("active", "gated", Some(LANDING_GATE)),
                landing_gate_packet("gate-run", "closed", "failed", HALF_RUN),
            ),
            (
                "a gate launched for another run is not this run's landing",
                half_landed("active", "gated", Some(LANDING_GATE)),
                landing_gate_packet("gate-run", "closed", "green", "another-run"),
            ),
            (
                "a packet that is not a gate-run is no gate",
                half_landed("active", "gated", Some(LANDING_GATE)),
                landing_gate_packet("ship-a-change", "closed", "green", HALF_RUN),
            ),
            (
                "a different gate than the one the step names",
                half_landed(
                    "active",
                    "gated",
                    Some("0d04ee3e-0000-4000-8000-000000000000"),
                ),
                landing_gate_packet("gate-run", "closed", "green", HALF_RUN),
            ),
        ] {
            assert!(gated_landing(&run, &gate).is_none(), "{why}");
        }
    }

    /// The whole backstop: one read of the gate the step names, the
    /// status PUT naming the claim, and the run read back. A run whose
    /// `building` names no landing costs no read at all.
    #[tokio::test]
    async fn report_completes_the_half_landed_building_through_the_claim_door() {
        use boss_jobs::flow_resources::EXIT_CLAIM_KEY;
        use reqwest::Method;
        type Calls = std::sync::Arc<std::sync::Mutex<Vec<(String, String, Option<Value>)>>>;
        let api = |calls: Calls, landed: Value| {
            move |m: Method, p: String, b: Option<Value>| {
                let (calls, landed) = (calls.clone(), landed.clone());
                async move {
                    calls.lock().unwrap().push((m.to_string(), p.clone(), b));
                    let gate = landing_gate_packet("gate-run", "closed", "green", HALF_RUN);
                    Ok(match (m.as_str(), p.as_str()) {
                        ("GET", p) if p == format!("/api/jobs/{LANDING_GATE}") => Some(gate),
                        ("GET", p) if p == format!("/api/jobs/{HALF_RUN}") => Some(landed),
                        _ => None,
                    })
                }
            }
        };
        let mut landed = half_landed("completed", "gated", Some(LANDING_GATE));
        landed["steps"][1]["status"] = json!("ready");

        let calls: Calls = Default::default();
        let after = end_landed_builder(
            &api(calls.clone(), landed.clone()),
            HALF_RUN,
            half_landed("active", "gated", Some(LANDING_GATE)),
        )
        .await
        .expect("ended");
        assert_eq!(after, landed, "the run as it stands after the write");
        let calls = calls.lock().unwrap().clone();
        let seen: Vec<(&str, &str)> = calls
            .iter()
            .map(|(m, p, _)| (m.as_str(), p.as_str()))
            .collect();
        assert_eq!(
            seen,
            vec![
                ("GET", format!("/api/jobs/{LANDING_GATE}").as_str()),
                (
                    "PUT",
                    format!("/api/jobs/{HALF_RUN}/steps/r-building").as_str()
                ),
                ("GET", format!("/api/jobs/{HALF_RUN}").as_str()),
            ]
        );
        assert_eq!(
            calls[1].2,
            Some(json!({ "status": "completed", EXIT_CLAIM_KEY: "claim-1" })),
            "the status alone and the claim it holds — no metadata"
        );

        let calls: Calls = Default::default();
        let untouched = half_landed("active", "", None);
        let after = end_landed_builder(&api(calls.clone(), landed), HALF_RUN, untouched.clone())
            .await
            .expect("nothing to do");
        assert_eq!(after, untouched);
        assert!(
            calls.lock().unwrap().is_empty(),
            "no landing named, no read"
        );
    }

    /// AN OLD WRITER, THEN THE NEW REPAIR READER (review 45b35c34 on car
    /// d81109d0). The landing rule before v4 wrote the gate-run under
    /// `gate_run.car`; a rollout can leave a half-landing that rule
    /// wrote for a `--report` built after it moved to `gate_run.id`. The
    /// repair reads the old key when the new one is absent, from the
    /// same gate's own record, and refuses a step naming two different
    /// gate-runs under the two keys — neither is the step's say-so.
    #[test]
    fn report_ends_a_half_landing_the_previous_landing_rule_wrote() {
        use boss_jobs::flow_resources::EXIT_CLAIM_KEY;
        use boss_jobs::gate_handoff::EVIDENCE_ID;
        let gate = landing_gate_packet("gate-run", "closed", "green", HALF_RUN);
        let old = half_landed_named("active", "gated", Some(json!({ "car": LANDING_GATE })));
        let (sid, put) = gated_landing(&old, &gate).expect("the old key still names the gate");
        assert_eq!(sid, "r-building");
        assert_eq!(
            put,
            json!({ "status": "completed", EXIT_CLAIM_KEY: "claim-1" })
        );

        let both = json!({ EVIDENCE_ID: LANDING_GATE, "car": LANDING_GATE });
        assert!(
            gated_landing(&half_landed_named("active", "gated", Some(both)), &gate).is_some(),
            "both keys naming the one gate-run agree"
        );

        let other = "0d04ee3e-0000-4000-8000-000000000000";
        for names in [
            json!({ EVIDENCE_ID: LANDING_GATE, "car": other }),
            json!({ EVIDENCE_ID: other, "car": LANDING_GATE }),
        ] {
            let run = half_landed_named("active", "gated", Some(names.clone()));
            assert!(
                gated_landing(&run, &gate).is_none(),
                "two gate-runs named is refused: {names}"
            );
            assert!(
                half_landed_building(&run).is_err(),
                "the conflict is a refusal, not an absence: {names}"
            );
        }
        assert!(
            gated_landing(
                &half_landed_named("active", "gated", Some(json!({ "car": other }))),
                &gate
            )
            .is_none(),
            "the old key naming another gate is still another gate"
        );
    }

    /// The backstop on conflicting evidence: no read of either gate-run
    /// and no write — the step is left as it stands for a hand.
    #[tokio::test]
    async fn report_leaves_a_building_naming_two_gate_runs_untouched() {
        use boss_jobs::gate_handoff::EVIDENCE_ID;
        use reqwest::Method;
        type Calls = std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>;
        let calls: Calls = Default::default();
        let api = {
            let calls = calls.clone();
            move |m: Method, p: String, _b: Option<Value>| {
                let calls = calls.clone();
                async move {
                    calls.lock().unwrap().push((m.to_string(), p));
                    Ok(Some(landing_gate_packet(
                        "gate-run", "closed", "green", HALF_RUN,
                    )))
                }
            }
        };
        let names = json!({ EVIDENCE_ID: LANDING_GATE,
                            "car": "0d04ee3e-0000-4000-8000-000000000000" });
        let run = half_landed_named("active", "gated", Some(names));
        let after = end_landed_builder(&api, HALF_RUN, run.clone())
            .await
            .expect("a refusal leaves the run, it does not fail the report");
        assert_eq!(after, run);
        assert!(
            calls.lock().unwrap().is_empty(),
            "conflicting evidence: no read, no write"
        );
    }

    /// The brief tells an analyst where its run ends; a builder's says
    /// nothing new — its green lands it.
    #[test]
    fn the_analyst_brief_says_its_run_ends_at_its_steps_record() {
        let mut settings = block();
        settings.profile = "analyst".into();
        let analyst = run_section("run-1", &settings, None);
        assert!(analyst.contains(ANALYST_ENDING), "{analyst}");
        settings.profile = "builder".into();
        assert!(!run_section("run-1", &settings, None).contains(ANALYST_ENDING));
    }

    /// THE FACT THAT LIVES TWICE (CLAUDE.md 9a). The `result` fork is
    /// authored in `infra/platform/workflows/agent-run.toml` as an
    /// enum; [`run_outcome`] matches its values here. A value added to
    /// the protocol and not to the match falls through to `None`, and
    /// `None` means "no terminal reached" — so `--report` would decline
    /// to record the run in `agent_runs` at all, and the spend of every
    /// run ending that way would be missing from the table the claim
    /// door reads. That is exactly what `delivered` would have done
    /// (backlog a9c6ed5b). Pinned against the bundle rather than a list
    /// spelled twice.
    #[test]
    fn every_value_the_protocol_admits_is_an_outcome_this_records() {
        let run =
            boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
                .expect("the platform bundle parses")
                .into_iter()
                .find(|w| w.kind == RUN_KIND)
                .expect("agent-run ships in the platform bundle");
        let field_type = run
            .steps
            .iter()
            .find(|s| s.title == BUILDING_SLUG)
            .expect("agent-run has a `building` step")
            .fields
            .iter()
            .find(|f| f.name == "result")
            .expect("building declares `result`")
            .field_type
            .clone();
        let values: Vec<&str> = field_type.split('|').collect();
        assert!(values.len() >= 4, "the fork is an enum: {field_type}");
        // A `handed` building is not an ending (backlog 87d1ae40): the run
        // ends on its `verdict`, so every value THAT step admits must be
        // an outcome too, read through the handed building.
        let verdict_type = run
            .steps
            .iter()
            .find(|s| s.title == boss_jobs::gate_handoff::VERDICT_SLUG)
            .expect("agent-run has a `verdict` step")
            .fields
            .iter()
            .find(|f| f.name == "result")
            .expect("verdict declares `result`")
            .field_type
            .clone();
        assert!(values.contains(&boss_jobs::gate_handoff::HANDED));
        for value in values {
            let verdicts: Vec<Option<&str>> = if value == boss_jobs::gate_handoff::HANDED {
                verdict_type.split('|').map(Some).collect()
            } else {
                vec![None]
            };
            for verdict in verdicts {
                let mut steps = vec![json!({
                    "spec_slug": BUILDING_SLUG, "status": "completed",
                    "metadata": { "result": value },
                })];
                if let Some(verdict) = verdict {
                    steps.push(json!({
                        "spec_slug": boss_jobs::gate_handoff::VERDICT_SLUG,
                        "status": "completed", "metadata": { "result": verdict },
                    }));
                }
                let packet = json!({
                    "id": "5b1d2c3e-0000-4000-8000-000000000002",
                    "kind": RUN_KIND,
                    "steps": steps,
                });
                assert!(
                    run_outcome(&packet).is_some(),
                    "the protocol admits `{value}` (verdict {verdict:?}) and this match does not"
                );
            }
        }
        // EVERY TERMINAL IS AN OUTCOME TOO (design da8b2b9d, backlog
        // c1d9eacf): the terminal is read FIRST, so a terminal the
        // protocol declares and this match does not name would read as
        // "no terminal reached" on a run whose `building` was skipped —
        // the run ended at dispatch, which carries no `result` at all.
        let terminals: Vec<&str> = run
            .steps
            .iter()
            .filter(|s| s.terminal.is_some())
            .map(|s| s.title.as_str())
            .collect();
        assert!(terminals.len() >= 4, "the protocol declares its terminals");
        for terminal in terminals {
            let packet = json!({
                "id": "5b1d2c3e-0000-4000-8000-000000000002",
                "kind": RUN_KIND,
                "steps": [
                    { "spec_slug": BUILDING_SLUG, "kind": "task", "status": "skipped",
                      "metadata": {} },
                    { "spec_slug": terminal, "kind": "outcome", "status": "completed",
                      "metadata": {} },
                ],
            });
            assert!(
                run_outcome(&packet).is_some(),
                "the protocol declares the terminal `{terminal}` and this match does not"
            );
        }
    }

    /// THE READER BEFORE THE WRITER (backlog dd49f300, design a0951d90).
    /// The design gives an evidence-only run its own `evidence-recorded`
    /// terminal in an agent-run version published after compatible
    /// readers land, so `landed` keeps meaning a car or a gate exists
    /// (run c09aa899 closed `landed` on a report saying no car, no gate).
    /// The packet render reads that terminal already (car abca29cd);
    /// this match did not, so the first run to reach it would read as
    /// "no terminal reached" and post no `agent_runs` row — its spend
    /// missing from the table the claim door reads. An evidence run did
    /// its work and recorded it: `success`, as an analyst's `delivered`.
    #[test]
    fn an_evidence_recorded_terminal_is_an_outcome_before_its_version_publishes() {
        let packet = json!({
            "id": "c09aa899-0000-4000-8000-000000000001",
            "kind": RUN_KIND,
            "steps": [
                { "spec_slug": BUILDING_SLUG, "kind": "task", "status": "completed",
                  "metadata": {} },
                { "spec_slug": "landed", "kind": "outcome", "status": "skipped",
                  "metadata": { "outcome_kind": "completed" } },
                { "spec_slug": EVIDENCE_TERMINAL, "kind": "outcome", "status": "completed",
                  "metadata": { "outcome_kind": "completed" } },
            ],
        });
        assert_eq!(EVIDENCE_TERMINAL, "evidence-recorded");
        assert_eq!(run_terminal(&packet), Some(EVIDENCE_TERMINAL));
        assert_eq!(run_outcome(&packet), Some("success"));

        // Before the terminal completes, the staged `evidence-only`
        // building result alone reads the same success (backlog 7fece209:
        // gate 4e3b36a1 went red when the protocol admitted it first).
        let reported = json!({
            "id": "c09aa899-0000-4000-8000-000000000001",
            "kind": RUN_KIND,
            "steps": [
                { "spec_slug": BUILDING_SLUG, "kind": "task", "status": "completed",
                  "metadata": { "result": "evidence-only" } },
            ],
        });
        assert_eq!(EVIDENCE_RESULT, "evidence-only");
        assert_eq!(run_terminal(&reported), None);
        assert_eq!(run_outcome(&reported), Some("success"));
    }

    /// A RUN ENDED AT DISPATCH READS ITS TERMINAL (backlog c1d9eacf,
    /// design da8b2b9d). `end_run_refused` completes the `refused`
    /// terminal of a run no executor ever held, and that aborted outcome
    /// SKIPS `building`, so `building` carries no `result`. Read off
    /// `building` alone such a run was unjudged — `None`, "no terminal
    /// yet" — on a run already closed (live run 1d4a6d9f, 2026-11-24:
    /// building skipped, refused completed, no result). The step shapes
    /// below are that run's, as the jobs API returned them.
    #[test]
    fn a_run_ended_refused_at_dispatch_reads_cancelled_off_its_terminal() {
        let packet = |building: &str, refused: &str| {
            let outcome = |slug: &str, status: &str| {
                json!({ "spec_slug": slug, "kind": "outcome", "status": status,
                        "metadata": { "outcome_kind": "aborted" } })
            };
            json!({
                "id": "1d4a6d9f-6a52-432b-bee3-4d8b21812b34",
                "kind": RUN_KIND,
                "steps": [
                    { "spec_slug": "briefed", "kind": "task", "status": "completed",
                      "metadata": { "prompt_bytes": "71229" } },
                    { "spec_slug": BUILDING_SLUG, "kind": "task", "status": building,
                      "metadata": {} },
                    { "spec_slug": "verdict", "kind": "task", "status": "skipped", "metadata": {} },
                    { "spec_slug": REPORTED_SLUG, "kind": "task", "status": "skipped",
                      "metadata": {} },
                    outcome("landed", "skipped"),
                    outcome("unreported", "skipped"),
                    outcome("refused", refused),
                    outcome("died", "skipped"),
                ],
            })
        };
        let ended = packet("skipped", "completed");
        assert_eq!(run_outcome(&ended), Some("cancelled"));
        // The release guard reads the same ending: such a run has
        // departed, not "still building".
        assert_eq!(crate::worktree_release::departed(&ended), Some("refused"));
        // A run still building has reached no terminal, and that is not
        // an outcome — the fallback to `building` reads nothing there.
        let open = packet("active", "pending");
        assert_eq!(run_outcome(&open), None);
        assert_eq!(crate::worktree_release::departed(&open), None);
    }

    /// A RUN HANDED TO ITS GATE ENDS ON ITS VERDICT (backlog 87d1ae40).
    /// While the verdict waits it has reached no terminal, and the report
    /// says so in the words of the gate — not the door that ends a run by
    /// hand, which would record a refusal of work that is at the gate.
    #[test]
    fn a_handed_run_reaches_its_terminal_on_the_verdict_and_waits_until_then() {
        let run = |verdict: Value| {
            json!({
                "id": "5b1d2c3e-0000-4000-8000-000000000003",
                "kind": RUN_KIND,
                "steps": [
                    { "spec_slug": BUILDING_SLUG, "status": "completed",
                      "metadata": { "result": "handed" } },
                    verdict,
                ],
            })
        };
        let waiting = run(json!({ "spec_slug": "verdict", "status": "ready", "metadata": {} }));
        assert_eq!(run_outcome(&waiting), None, "the verdict has not come");
        assert!(awaiting_verdict(&waiting));
        let line = reported_waiting_line("5b1d2c3e", "pending", &waiting).expect("a line");
        assert!(
            line.contains("handed") && line.contains("verdict"),
            "{line}"
        );
        assert!(!line.contains("boss step complete"), "{line}");
        for (verdict, outcome) in [
            ("gated", "success"),
            ("refused", "cancelled"),
            ("died", "failed"),
        ] {
            let ended = run(json!({ "spec_slug": "verdict", "status": "completed",
                "metadata": { "result": verdict } }));
            assert_eq!(run_outcome(&ended), Some(outcome), "{verdict}");
            assert!(!awaiting_verdict(&ended));
        }
    }

    /// The refusal hands over the door (backlog 2e4d7624). A refusal
    /// that names the condition and no command leaves the run holding
    /// its slot against the concurrent-run cap, and the next dispatch
    /// pays for it with a 409. Every value it names is held to the
    /// protocol's own enum, so the door cannot name a result the
    /// Workflow row stopped admitting (CLAUDE.md 9a).
    #[test]
    fn the_no_terminal_refusal_names_the_command_that_ends_the_run() {
        let line = no_terminal_line("5b1d2c3e");
        assert!(
            line.contains("boss step complete 5b1d2c3e --step building --field result=refused"),
            "the refusal must name the command that ends a refused run: {line}"
        );

        let run =
            boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
                .expect("the platform bundle parses")
                .into_iter()
                .find(|w| w.kind == RUN_KIND)
                .expect("agent-run ships in the platform bundle");
        let field_type = run
            .steps
            .iter()
            .find(|s| s.title == BUILDING_SLUG)
            .expect("agent-run has a `building` step")
            .fields
            .iter()
            .find(|f| f.name == "result")
            .expect("building declares `result`")
            .field_type
            .clone();
        for value in ["refused", "delivered", "gated", "died"] {
            assert!(
                field_type.split('|').any(|v| v == value),
                "the refusal names `{value}` and the row declares {field_type}"
            );
            assert!(
                line.contains(value),
                "the fork has a `{value}` branch the refusal does not name: {line}"
            );
        }
    }

    #[test]
    fn the_report_rides_the_packet_and_the_step_as_their_own_fields() {
        let r = Report {
            summary: "packet x, branch y, sha z".into(),
            spend_usd: Some(3.5),
            meter: None,
            tokens: Some(Tokens::Total(1000)),
        };
        let patch = report_patch(&r);
        assert_eq!(patch["report"], "packet x, branch y, sha z");
        assert_eq!(
            patch["spend_usd"], 3.5,
            "a number on the packet, as the schema says"
        );
        assert_eq!(patch["tokens"], 1000);
        // The step's fields, and only those — the merge door keeps the
        // step's own keys (e39a9d2a).
        assert_eq!(
            reported_writes(&r),
            json!({ "summary": "packet x, branch y, sha z", "spend_usd": "3.5",
                    "tokens": "1000" }),
            "string fields on the row"
        );
        // Nothing is written for what was not given.
        let bare = Report {
            summary: "s".into(),
            spend_usd: None,
            meter: None,
            tokens: None,
        };
        assert!(report_patch(&bare).get("spend_usd").is_none());
        assert_eq!(reported_writes(&bare), json!({ "summary": "s" }));
    }

    /// A SECOND `--report` on a run already in `agent_runs` writes
    /// nothing — the row is insert-once on `run_id` — and until
    /// 2026-09-22 the verb never said so: it printed the price of the
    /// row already held as though it described the command just run.
    /// Measured on run 54f43757 (backlog b4fd594e): a report carrying
    /// `--tokens 300000,17000` was answered "unpriced — a total-only
    /// token count", which was true of the FIRST report an hour
    /// earlier and of nothing the caller had done. A differing count
    /// is a correction the record cannot take, so it is REFUSED, and
    /// the refusal names both figures rather than the rule.
    #[test]
    fn a_second_report_with_a_different_count_is_refused_naming_the_row_it_did_not_change() {
        let out = json!({
            "recorded": false,
            "run": {
                "run_id": "54f43757", "usd_micros": 1_575_000,
                "total_tokens": 210_000, "recorded_at": "2026-09-19T05:40:33Z",
            },
        });
        let r = Report {
            summary: "handback".into(),
            spend_usd: None,
            meter: None,
            tokens: Some(Tokens::Split {
                input: 300_000,
                output: 17_000,
            }),
        };
        let why = record_line("54f43757", "agent-claude", Some(&out), &r)
            .expect_err("a differing second report is refused");
        assert!(why.contains("210000 total"), "the row it holds: {why}");
        assert!(
            why.contains("300000 in / 17000 out"),
            "the figure that is missing: {why}"
        );
        assert!(
            why.contains("2026-09-19T05:40:33Z"),
            "when it was held: {why}"
        );
        assert!(why.contains("insert-once"), "why nothing changed: {why}");
        assert!(
            !why.contains("total-only count"),
            "the old message blamed a shape this report did not send: {why}"
        );
    }

    /// THE ROW THAT HELD NO COUNT (backlog b5a3a174): the door answers
    /// `replaced: true` when this report took a placeholder's place,
    /// and the verb says so — a line, not a refusal — naming when the
    /// row it replaced was recorded.
    #[test]
    fn a_report_that_replaced_a_row_holding_no_count_says_so_and_is_not_a_refusal() {
        let out = json!({
            "recorded": true, "replaced": true,
            "run": {
                "run_id": "ca00400b", "usd_micros": 4_200_000,
                "input_tokens": 740_000, "output_tokens": 21_000,
                "recorded_at": "2026-10-08T15:27:30Z",
                "detail": { "replaced": { "recorded_at": "2026-10-08T15:26:14Z",
                                          "total_tokens": null, "usd_micros": null } },
            },
        });
        let r = Report {
            summary: "handback".into(),
            spend_usd: None,
            meter: None,
            tokens: Some(Tokens::Split {
                input: 740_000,
                output: 21_000,
            }),
        };
        let line = record_line("ca00400b", "agent-claude", Some(&out), &r)
            .expect("a report that priced the run is not a refusal");
        assert!(line.contains("$4.2000"), "the figure it now holds: {line}");
        assert!(line.contains("REPLACED"), "{line}");
        assert!(
            line.contains("2026-10-08T15:26:14Z"),
            "the row it replaced: {line}"
        );
        assert!(line.contains("held no count"), "{line}");
    }

    /// The benign half of the same answer. A retry after a failed
    /// report carries the SAME count — that is what the idempotent
    /// `run_id` is for — so it is not a refusal; it is a statement
    /// that the row already there is the record. It must not advise
    /// `--tokens IN,OUT`: nothing this caller can send would change
    /// the row, and advice that cannot be acted on is the restated
    /// rule the packet named.
    #[test]
    fn a_retried_report_with_the_same_count_says_the_row_is_unchanged_and_advises_nothing() {
        let out = json!({
            "recorded": false,
            "run": {
                "run_id": "54f43757", "usd_micros": 1_575_000,
                "total_tokens": 210_000, "recorded_at": "2026-09-19T05:40:33Z",
            },
        });
        let r = Report {
            summary: "handback".into(),
            spend_usd: None,
            meter: None,
            tokens: Some(Tokens::Total(210_000)),
        };
        let line = record_line("54f43757", "agent-claude", Some(&out), &r)
            .expect("an identical retry is not a refusal");
        assert!(line.contains("already held"), "{line}");
        assert!(line.contains("unchanged"), "{line}");
        assert!(
            !line.contains("Give --tokens"),
            "advice that cannot be acted on: {line}"
        );
    }

    /// The first record still says what its figure rests on, and a
    /// blended one still asks for the split — that advice IS
    /// actionable here, because the next report is the first one.
    #[test]
    fn a_first_record_names_its_basis_beside_the_figure() {
        let split = json!({
            "recorded": true,
            "run": { "usd_micros": 4_200_000, "input_tokens": 740_000, "output_tokens": 21_000 },
        });
        let r = Report {
            summary: "s".into(),
            spend_usd: None,
            meter: None,
            tokens: Some(Tokens::Split {
                input: 740_000,
                output: 21_000,
            }),
        };
        let line = record_line("54f43757", "agent-claude", Some(&split), &r).expect("recorded");
        assert!(line.contains("$4.2000"), "{line}");
        assert!(line.contains("measured split"), "{line}");

        let blended = json!({
            "recorded": true,
            "run": { "usd_micros": 1_575_000, "total_tokens": 210_000 },
        });
        let r = Report {
            summary: "s".into(),
            spend_usd: None,
            meter: None,
            tokens: Some(Tokens::Total(210_000)),
        };
        let line = record_line("54f43757", "agent-claude", Some(&blended), &r).expect("recorded");
        assert!(line.contains("BLENDED, not measured"), "{line}");
        // The advice is metering now (backlog e6b2066f): a typed split
        // omits the cache reads that are most of a run.
        assert!(line.contains("pass --transcript"), "{line}");

        let metered = json!({
            "recorded": true,
            "run": {
                "usd_micros": 1_147_700, "input_tokens": 40, "output_tokens": 9_000,
                "cache_read_tokens": 1_470_000, "cache_write_tokens": 30_000,
            },
        });
        let line = record_line("54f43757", "agent-claude", Some(&metered), &r).expect("recorded");
        assert!(line.contains("$1.1477"), "{line}");
        assert!(line.contains("METERED"), "{line}");
        assert!(!line.contains("--transcript"), "nothing to advise: {line}");

        let unpriced = json!({ "recorded": true, "run": { "total_tokens": null } });
        let r = Report {
            summary: "s".into(),
            spend_usd: None,
            meter: None,
            tokens: None,
        };
        let line = record_line("54f43757", "agent-claude", Some(&unpriced), &r).expect("recorded");
        assert!(line.contains("unpriced"), "{line}");
        assert!(line.contains("recorded in full either way"), "{line}");
    }

    /// A METERED run the card cannot price is unpriced BY NAME (backlog
    /// 6bb85880): its four counts are all there, so the only thing
    /// missing is a row for the model it ran on — and the line says
    /// which model, and that no neighbour's rate stands in for it.
    /// Advising `--transcript` here would send the operator to re-read
    /// a transcript that was already read.
    #[test]
    fn a_metered_run_on_a_model_the_card_does_not_name_is_unpriced_by_name() {
        let out = json!({
            "recorded": true,
            "run": {
                "model": "opus-9-9", "usd_micros": null,
                "input_tokens": 40, "output_tokens": 9_000,
                "cache_read_tokens": 1_470_000, "cache_write_tokens": 30_000,
            },
        });
        let r = Report {
            summary: "s".into(),
            spend_usd: None,
            meter: None,
            tokens: None,
        };
        let line = record_line("54f43757", "agent-claude", Some(&out), &r).expect("recorded");
        assert!(line.contains("unpriced"), "{line}");
        assert!(line.contains("`opus-9-9`"), "names the model: {line}");
        assert!(line.contains("never a neighbour"), "{line}");
        assert!(!line.contains("--transcript"), "already metered: {line}");
    }

    #[test]
    fn the_runs_cpu_is_resolved_to_its_registered_id() {
        let agents = vec![json!({ "id": "agent-claude", "aliases": ["claude@algedonic.dev"] })];
        assert_eq!(
            resolve_agent(&agents, "claude@algedonic.dev").as_deref(),
            Some("agent-claude")
        );
        assert_eq!(
            resolve_agent(&agents, "agent-claude").as_deref(),
            Some("agent-claude")
        );
        assert_eq!(resolve_agent(&agents, "nobody@example.test"), None);
    }
}

// ---------------------------------------------------------------------
// The wire, against an in-memory jobs API: a stub that serves the
// packet and the workflow row, answers the claim, files the run with
// its steps, and applies the step PUT — so the verb's whole sequence
// is observed, not assumed.
// ---------------------------------------------------------------------
#[cfg(test)]
pub(crate) mod wire_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    pub(crate) const PACKET: &str = "39d0b528-ff69-4cb8-ba82-408b641da66c";
    pub(crate) const RUN: &str = "5b1d2c3e-0000-4000-8000-000000000001";

    /// These fixtures have no urgent work unless they explicitly supply
    /// a queue. An unstubbed read is no longer admission evidence. The
    /// door reads the caller's own rows, `held=own`, and requires its
    /// echo (backlog fa402f71).
    fn no_urgent_work() -> Answer {
        ("200 OK", json!({"for": {"ids": ["agent-claude", "claude@algedonic.dev"], "roles": [], "held": "own"}, "data": [], "total": 0, "truncated": false}).to_string())
    }

    #[derive(Clone)]
    pub(crate) struct Log {
        /// Every request: (method, path, body).
        pub(crate) calls: Arc<Mutex<Vec<(String, String, Value)>>>,
    }

    /// One request as the stub reads it: method, path (query stripped),
    /// the full target, and the JSON body.
    type Answer = (&'static str, String);

    /// A step PUT on the run, answered as the END STATE of design
    /// 93d2bddb answers it (e39a9d2a): a body carrying `metadata` is
    /// refused, one carrying the status alone lands. One stage stricter
    /// than the live server — which refuses only a body that OMITS a
    /// stored key — so the run's completions are pinned to the form that
    /// survives the tighten, and a slide back to a read-merge-write PUT
    /// fails here rather than on the day the tighten lands.
    fn run_step_put(body: &Value) -> Answer {
        if body.get("metadata").is_some() {
            (
                "409 Conflict",
                r#"{"error":"a step PUT carries no metadata; use the merge door"}"#.into(),
            )
        } else {
            ("204 No Content", String::new())
        }
    }

    /// The run's `building` step as the agent-run row files it: pending
    /// behind `briefed`, held by nobody.
    pub(crate) fn unplaced_building() -> Value {
        json!({ "id": "run-building", "spec_slug": "building", "status": "pending",
                "metadata": {} })
    }

    /// What placing a run's Building needs from a stub (2f7b8c00): the
    /// agents registry ([`live_agents`]) and the assignee PUT, KEPT on the
    /// stored run so the read-back sees it. Every dispatch now places it
    /// or refuses (review fb32661d), so a stub that files a run answers
    /// these two; `None` for every other request.
    pub(crate) fn placement_answer(
        run: &Mutex<Option<Value>>,
        run_id: &str,
        method: &str,
        path: &str,
        body: &Value,
    ) -> Option<Answer> {
        match (method, path) {
            ("GET", "/api/agents") => {
                // [`live_agents`], and a row for the example login the
                // tests that sign as a person dispatch with.
                let mut agents = live_agents();
                agents["data"].as_array_mut().into_iter().for_each(|rows| {
                    rows.push(json!({
                        "id": "agent-example", "default_model": "opus-5[1m]",
                        "aliases": [boss_testing::test_values::example_email()],
                    }))
                });
                agents["total"] = json!(3);
                Some(("200 OK", agents.to_string()))
            }
            _ => kept_placement(run, run_id, method, path, body),
        }
    }

    /// The assignee PUT on the run's Building alone, kept on the stored
    /// run — for a stub that serves an agents registry of its own.
    pub(crate) fn kept_placement(
        run: &Mutex<Option<Value>>,
        run_id: &str,
        method: &str,
        path: &str,
        body: &Value,
    ) -> Option<Answer> {
        match (method, path) {
            ("PUT", p) if p == format!("/api/jobs/{run_id}/steps/run-building") => {
                if let Some(filed) = run.lock().unwrap().as_mut()
                    && let Some(who) = body.get("assignee_id")
                {
                    for step in filed["steps"].as_array_mut().into_iter().flatten() {
                        if step["id"] == "run-building" {
                            step["assignee_id"] = who.clone();
                        }
                    }
                }
                Some(run_step_put(body))
            }
            _ => None,
        }
    }

    /// The HTTP loop every stub here shares: reads one request per
    /// connection, logs it, and answers with what `route` says.
    ///
    /// EACH CONNECTION IN A TASK OF ITS OWN, as the real jobs API serves
    /// them (review fae63341, N2). It used to read one connection at a
    /// time with no timeout, and a launch abandons its pid-receipt PATCH
    /// once the child has exited — after the kernel has completed the
    /// connect. The stub then read that connection for ever, the ending's
    /// PATCH waited unaccepted behind it, and the test hung: 7 times in
    /// about 100 module runs beside 6 other test binaries, and once on
    /// main before this car added a test.
    pub(crate) async fn serve<F>(route: F) -> (String, Log)
    where
        F: Fn(&str, &str, &str, &Value) -> Answer + Send + Sync + 'static,
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let log = Log {
            calls: Arc::new(Mutex::new(Vec::new())),
        };
        let l = log.clone();
        let route = Arc::new(route);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let (l, route) = (l.clone(), route.clone());
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 65536];
                    let mut want = None;
                    loop {
                        match sock.read(&mut chunk).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                        if want.is_none()
                            && let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                        {
                            let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
                            let len = head
                                .lines()
                                .find_map(|l| l.strip_prefix("content-length:"))
                                .and_then(|v| v.trim().parse::<usize>().ok())
                                .unwrap_or(0);
                            want = Some(end + 4 + len);
                        }
                        if want.is_some_and(|w| buf.len() >= w) {
                            break;
                        }
                    }
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    let mut words = text.split_whitespace();
                    let method = words.next().unwrap_or("GET").to_string();
                    let target = words.next().unwrap_or("/").to_string();
                    let body: Value = text
                        .split("\r\n\r\n")
                        .nth(1)
                        .and_then(|b| serde_json::from_str(b).ok())
                        .unwrap_or(Value::Null);
                    l.calls
                        .lock()
                        .unwrap()
                        .push((method.clone(), target.clone(), body.clone()));
                    let path = target.split('?').next().unwrap_or("").to_string();
                    let (status, resp) = route(&method, &path, &target, &body);
                    let out = format!(
                        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n{resp}",
                        resp.len()
                    );
                    let _ = sock.write_all(out.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        (format!("http://{addr}"), log)
    }

    /// The stub: a packet at `build`, the workflow row, and the run it
    /// files. The claim answers 409 when `claim_conflict` is set. The
    /// instance declares no edit level (the converged, undeclared case
    /// every instance is in today).
    async fn stub(packet: Value, row: Value, claim_conflict: bool) -> (String, Log) {
        stub_at_level(packet, row, claim_conflict, Some(None)).await
    }

    /// `level`: `None` = the instance has no level door at all (404, a
    /// server from before a479faf7); `Some(None)` = the door answers
    /// `null`; `Some(Some(tier))` = a declared level.
    async fn stub_at_level(
        packet: Value,
        row: Value,
        claim_conflict: bool,
        level: Option<Option<&'static str>>,
    ) -> (String, Log) {
        stub_losing(packet, row, claim_conflict, level, 0, 0).await
    }

    /// `lost`: how many merges onto the run's steps answer 204 and store
    /// nothing — the shape run 6b6fe011 met on 2026-09-25, when a
    /// concurrent whole-row write erased `prompt_bytes` after the merge
    /// door had answered (backlog e381689d). Every other merge is
    /// stored, so a read-back sees exactly what the door kept.
    /// `raced`: how many step PUTs on the run answer the 409 the jobs
    /// API now gives a write whose read another writer moved
    /// (its `code` is [`boss_jobs::step_metadata_write::STEP_CHANGED_CODE`];
    /// the stub's words are its own, so a match on the words misses it).
    async fn stub_losing(
        packet: Value,
        row: Value,
        claim_conflict: bool,
        level: Option<Option<&'static str>>,
        lost: usize,
        raced: usize,
    ) -> (String, Log) {
        stub_racing(packet, row, claim_conflict, level, lost, raced, false).await
    }

    /// [`stub_losing`], and `won_by_another`: the writer each lost race
    /// loses TO completes `briefed` itself (a coordinator finishing the
    /// run by hand, as on ea76e79f), so a re-read sees it completed.
    async fn stub_racing(
        packet: Value,
        row: Value,
        claim_conflict: bool,
        level: Option<Option<&'static str>>,
        lost: usize,
        raced: usize,
        won_by_another: bool,
    ) -> (String, Log) {
        stub_racing_with_trains(
            packet,
            row,
            claim_conflict,
            level,
            lost,
            raced,
            won_by_another,
            Vec::new(),
        )
        .await
    }

    async fn stub_racing_with_trains(
        packet: Value,
        row: Value,
        claim_conflict: bool,
        level: Option<Option<&'static str>>,
        lost: usize,
        raced: usize,
        won_by_another: bool,
        trains: Vec<Value>,
    ) -> (String, Log) {
        let run: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        let lost = Arc::new(Mutex::new(lost));
        let raced = Arc::new(Mutex::new(raced));
        serve(move |method, path, target, body| {
            // Who the run's Building belongs to (2f7b8c00): placed and
            // read back, before any raced `briefed` write.
            if let Some(answer) = placement_answer(&run, RUN, method, path, body) {
                return answer;
            }
            let (status, resp): (&str, String) = match (method, path) {
                ("GET", "/api/jobs/assignments") => no_urgent_work(),
                    ("GET", p) if p == format!("/api/jobs/{PACKET}") => {
                        ("200 OK", packet.to_string())
                    }
                    ("GET", "/api/tenant/edit-level") => match level {
                        None => ("404 Not Found", "no such route".into()),
                        Some(l) => (
                            "200 OK",
                            json!({ "edit_level": l, "manifest": "/opt/boss/tenant/seeds/tenant.toml" }).to_string(),
                        ),
                    },
                    // The landed-work read (a7837d81): no car names
                    // this packet, so nothing is refused here.
                    ("GET", "/api/jobs") if target.contains("kind=pr-train") => {
                        ("200 OK", json!({"data":trains,"total":trains.len()}).to_string())
                    }
                    ("GET", "/api/jobs") => {
                        ("200 OK", json!({ "data": [], "total": 0 }).to_string())
                    }
                    ("GET", "/api/workflows/backlog-item") => ("200 OK", row.to_string()),
                    ("POST", p) if p.ends_with("/claim") => {
                        if claim_conflict {
                            (
                                "409 Conflict",
                                json!({ "error": "step already claimed or not claimable", "holder": "emp-someone", "status": "active" }).to_string(),
                            )
                        } else {
                            {
                                let claimed_id = p.rsplit('/').nth(1).unwrap_or("");
                                let mut receipt = packet.get("steps").and_then(Value::as_array)
                                    .and_then(|steps| steps.iter().find(|step| step.get("id").and_then(Value::as_str) == Some(claimed_id)))
                                    .cloned().unwrap_or_else(|| json!({"status": "active"}));
                                receipt["status"] = json!("active");
                                ("200 OK", receipt.to_string())
                            }
                        }
                    }
                    ("POST", "/api/jobs") => {
                        let mut filed = body.clone();
                        filed["id"] = json!(RUN);
                        filed["steps"] = json!([
                            { "id": "run-claimed", "spec_slug": "claimed", "status": "completed", "metadata": {} },
                            { "id": "run-briefed", "spec_slug": "briefed", "status": "ready",
                              "metadata": { "authority_role": "platform-admin" } },
                            { "id": "run-building", "spec_slug": "building", "status": "pending", "metadata": {} },
                        ]);
                        *run.lock().unwrap() = Some(filed);
                        ("201 Created", json!({ "id": RUN }).to_string())
                    }
                    ("GET", p) if p == format!("/api/jobs/{RUN}") => {
                        match run.lock().unwrap().clone() {
                            Some(r) => ("200 OK", r.to_string()),
                            None => ("404 Not Found", "no such job".into()),
                        }
                    }
                    ("PUT", p) if p.starts_with(&format!("/api/jobs/{RUN}/steps/")) => {
                        let mut left = raced.lock().unwrap();
                        if *left > 0 {
                            *left -= 1;
                            if won_by_another
                                && let Some(filed) = run.lock().unwrap().as_mut()
                            {
                                for step in filed["steps"].as_array_mut().into_iter().flatten() {
                                    if step["id"] == "run-briefed" {
                                        step["status"] = json!("completed");
                                    }
                                }
                            }
                            (
                                "409 Conflict",
                                json!({
                                    "error": "the stub lost a step race",
                                    "code": boss_jobs::step_metadata_write::STEP_CHANGED_CODE,
                                    "step_id": "run-briefed",
                                })
                                .to_string(),
                            )
                        } else {
                            run_step_put(body)
                        }
                    }
                    // The run's step merge door: `briefed`'s fields,
                    // stored on the step unless this merge is one the
                    // stub was told to lose.
                    ("PATCH", p) if p.starts_with(&format!("/api/jobs/{RUN}/steps/")) => {
                        let mut left = lost.lock().unwrap();
                        if *left > 0 {
                            *left -= 1;
                        } else {
                            stub_merge(&run, RUN, p, body);
                        }
                        ("204 No Content", String::new())
                    }
                    // The edge onto the CLAIMED step (dd6d44b7) — on
                    // the packet, not the run.
                    ("PATCH", p) if p.starts_with(&format!("/api/jobs/{PACKET}/steps/")) => {
                        ("204 No Content", String::new())
                    }
                    _ => ("404 Not Found", format!("unstubbed {method} {target}")),
                };
            (status, resp)
        })
        .await
    }

    /// The live agents registry as read 2026-10-07 (`boss-api GET
    /// /api/agents`): two rows, Codex's with no role.
    pub(crate) fn live_agents() -> Value {
        json!({ "total": 2, "data": [
            { "id": "agent-claude", "display_name": "Claude (engineering)", "default_model": "opus-5[1m]",
              "role": "engineering-agent", "aliases": ["claude@algedonic.dev"] },
            { "id": "agent-codex", "display_name": "Codex (engineering)", "default_model": "gpt-6.1-sol",
              "role": null, "aliases": ["codex@algedonic.dev"] },
        ]})
    }

    /// A jobs API that KEEPS what it is sent (backlog 2f7b8c00): the
    /// agents registry, the packet, and a run whose steps hold their
    /// assignee, status and merged fields and whose metadata merges —
    /// so a test reads the run the way an operator would, after the
    /// fact. `building` is born PENDING and opens when `briefed`
    /// completes, as the agent-run row orders them.
    pub(crate) async fn keeping_stub(
        packet: Value,
        row: Value,
        agents: Value,
    ) -> (String, Log, Arc<Mutex<Option<Value>>>) {
        let run: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        let held = run.clone();
        let (base, log) = serve(move |method, path, target, body| {
            let run_step = format!("/api/jobs/{RUN}/steps/");
            match (method, path) {
                ("GET", "/api/jobs/assignments") => no_urgent_work(),
                ("GET", "/api/agents") => ("200 OK", agents.to_string()),
                ("GET", p) if p == format!("/api/jobs/{PACKET}") => ("200 OK", packet.to_string()),
                ("GET", "/api/tenant/edit-level") => {
                    ("200 OK", json!({ "edit_level": null }).to_string())
                }
                ("GET", "/api/jobs") => ("200 OK", json!({ "data": [], "total": 0 }).to_string()),
                ("GET", "/api/workflows/backlog-item") => ("200 OK", row.to_string()),
                ("POST", p) if p.starts_with(&format!("/api/jobs/{PACKET}/")) && p.ends_with("/claim") => {
                    ("200 OK", json!({ "status": "active" }).to_string())
                }
                // The run's own claim door: a READY step becomes ACTIVE.
                // (Who may is the door's judgement and is tested where
                // the signer is visible, in `dispatch_started`.)
                ("POST", p) if p.starts_with(&run_step) && p.ends_with("/claim") => {
                    let sid = p[run_step.len()..].trim_end_matches("/claim").to_string();
                    let mut guard = held.lock().unwrap();
                    let step = guard.as_mut().and_then(|filed| {
                        filed["steps"]
                            .as_array_mut()?
                            .iter_mut()
                            .find(|s| s["id"] == sid.as_str() && s["status"] == "ready")
                    });
                    match step {
                        Some(step) => {
                            step["status"] = json!("active");
                            ("200 OK", json!({ "status": "active" }).to_string())
                        }
                        None => ("409 Conflict", json!({ "error": "not claimable" }).to_string()),
                    }
                }
                ("PATCH", p) if p.starts_with(&format!("/api/jobs/{PACKET}/steps/")) => {
                    ("204 No Content", String::new())
                }
                ("POST", "/api/jobs") => {
                    let mut filed = body.clone();
                    filed["id"] = json!(RUN);
                    filed["steps"] = json!([
                        { "id": "run-claimed", "spec_slug": "claimed", "status": "completed", "metadata": {} },
                        { "id": "run-briefed", "spec_slug": "briefed", "status": "ready",
                          "metadata": { "authority_role": "platform-admin" } },
                        { "id": "run-building", "spec_slug": "building", "status": "pending",
                          "metadata": { "authority_role": "platform-admin",
                                        "worker_start_expectation": { "schema": 1, "minutes": 15 } } },
                    ]);
                    *held.lock().unwrap() = Some(filed);
                    ("201 Created", json!({ "id": RUN }).to_string())
                }
                ("GET", p) if p == format!("/api/jobs/{RUN}") => match held.lock().unwrap().clone() {
                    Some(r) => ("200 OK", r.to_string()),
                    None => ("404 Not Found", "no such job".into()),
                },
                ("PATCH", p) if p == format!("/api/jobs/{RUN}/metadata") => {
                    if let Some(filed) = held.lock().unwrap().as_mut()
                        && let (Some(md), Some(sent)) =
                            (filed["metadata"].as_object_mut(), body.as_object())
                    {
                        for (k, v) in sent {
                            md.insert(k.clone(), v.clone());
                        }
                    }
                    ("204 No Content", String::new())
                }
                ("PATCH", p) if p.starts_with(&run_step) => {
                    stub_merge(&held, RUN, p, body);
                    ("204 No Content", String::new())
                }
                ("POST", p) if p.starts_with(&run_step) && p.ends_with("/metadata/records") => {
                    stub_record(&held, RUN, p, body)
                }
                ("PUT", p) if p.starts_with(&run_step) => {
                    if body.get("metadata").is_some() {
                        return run_step_put(body);
                    }
                    let sid = &p[run_step.len()..];
                    if let Some(filed) = held.lock().unwrap().as_mut()
                        && let Some(steps) = filed["steps"].as_array_mut()
                    {
                        for step in steps.iter_mut().filter(|s| s["id"] == sid) {
                            for key in ["assignee_id", "status"] {
                                if let Some(v) = body.get(key) {
                                    step[key] = v.clone();
                                }
                            }
                        }
                        // `building` opens when `briefed` is done.
                        if sid == "run-briefed" && body["status"] == "completed" {
                            for step in steps.iter_mut().filter(|s| s["id"] == "run-building") {
                                step["status"] = json!("ready");
                            }
                        }
                    }
                    ("204 No Content", String::new())
                }
                _ => ("404 Not Found", format!("unstubbed {method} {target}")),
            }
        })
        .await;
        (base, log, run)
    }

    /// THE NOMINATION (backlog 2f7b8c00). Measured 2026-10-04 on three
    /// fresh Codex runs and again on this car's own run (f7c7891b): the
    /// run's Building opened READY and assigned by the dispatcher
    /// service's env-executor lane, whoever the run's `agent` was. The
    /// verb now places it with the run's own agent — the REGISTERED id
    /// of the dispatching login — while it is still pending, so it is
    /// born placed.
    #[tokio::test]
    async fn a_runs_building_is_placed_with_the_runs_own_agent_before_it_opens() {
        for (login, registered) in [
            ("codex@algedonic.dev", "agent-codex"),
            ("claude@algedonic.dev", "agent-claude"),
        ] {
            let (base, log, run) =
                keeping_stub(packet_without_projection(), row_with_block(), live_agents()).await;
            dispatch_at(
                &crate::sor_client::machine_client().unwrap(),
                &base,
                &repo(),
                PACKET,
                None,
                None,
                &Overrides::default(),
                false,
                login,
                "emp-david",
                "boss-dev-0",
                BriefSource::Handed {
                    prompt: "p",
                    session: None,
                },
            )
            .await
            .unwrap();
            let run = run.lock().unwrap().clone().unwrap();
            assert_eq!(run["steps"][2]["assignee_id"], registered, "{login}");
            assert_eq!(run["steps"][2]["status"], "ready");
            assert_eq!(run["metadata"]["agent"], login, "the run signs as before");
            let calls = log.calls.lock().unwrap();
            let at = |want: &dyn Fn(&(String, String, Value)) -> bool| {
                calls.iter().position(want).expect("the call was made")
            };
            let placed = at(&|(m, p, b)| {
                m == "PUT" && p.ends_with("/steps/run-building") && b["assignee_id"] == registered
            });
            let opened = at(&|(m, p, b)| {
                m == "PUT" && p.ends_with("/steps/run-briefed") && b["status"] == "completed"
            });
            assert!(
                placed < opened,
                "placed while pending, before `briefed` opens it"
            );
        }
    }

    /// A NAMED PACKET IS RECORDED AS NAMED (backlog c9dd306a): a run
    /// whose caller named its packet says so, with the packet the name
    /// resolved to, so it is never mistaken for one the queue chose.
    #[tokio::test]
    async fn a_run_whose_caller_named_the_packet_records_it_as_named() {
        let (base, _log, run) =
            keeping_stub(packet_without_projection(), row_with_block(), live_agents()).await;
        dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            None,
            None,
            &Overrides::default(),
            false,
            "claude@algedonic.dev",
            "emp-david",
            "boss-dev-0",
            BriefSource::Handed {
                prompt: "p",
                session: None,
            },
        )
        .await
        .unwrap();
        let run = run.lock().unwrap().clone().unwrap();
        assert_eq!(
            run["metadata"][boss_jobs::agent_runs::SELECTED_BY_KEY],
            json!({ "named": PACKET }),
            "{run}"
        );
    }

    /// ONE ALIAS ON TWO ROWS NAMES NOBODY (review f7f0b689, N3). The
    /// resolver took the first row an alias matched, so a dispatch placed
    /// the run's Building with whichever row sorted first.
    #[tokio::test]
    async fn an_alias_two_rows_carry_places_the_building_with_neither() {
        let mut agents = live_agents();
        agents["total"] = json!(3);
        agents["data"].as_array_mut().unwrap().insert(
            0,
            json!({ "id": "agent-other", "default_model": "opus-5[1m]",
                    "aliases": ["claude@algedonic.dev"] }),
        );
        assert_eq!(
            resolve_agent(agents["data"].as_array().unwrap(), "claude@algedonic.dev"),
            None
        );
        assert_eq!(
            resolve_agent(agents["data"].as_array().unwrap(), "codex@algedonic.dev").as_deref(),
            Some("agent-codex")
        );
        let (base, log, run) =
            keeping_stub(packet_without_projection(), row_with_block(), agents).await;
        let err = handed_dispatch_refusal(&base).await;
        assert!(err.contains("names no single row"), "{err}");
        let run = run.lock().unwrap().clone().unwrap();
        assert!(
            run["steps"][2].get("assignee_id").is_none(),
            "placed with nobody"
        );
        assert_placed_with_nobody_and_never_briefed(&log, &err);
    }

    /// A REGISTRY THAT CANNOT BE READ REFUSES THE DISPATCH (review
    /// fb32661d, P1). It used to change nothing — no assignment sent and
    /// the dispatch going on, "the dispatcher service nominates it, as
    /// before" — but that matchmaker is retired (e1eaf72b), and a run
    /// whose Building nobody holds is one its own `--started` refuses.
    #[tokio::test]
    async fn an_unreadable_registry_refuses_the_dispatch_before_the_prompt() {
        // No `total`: a registry the verb cannot read whole.
        let (base, log, _run) = keeping_stub(
            packet_without_projection(),
            row_with_block(),
            json!({ "data": [] }),
        )
        .await;
        let err = handed_dispatch_refusal(&base).await;
        assert!(err.contains("registered id"), "{err}");
        assert_placed_with_nobody_and_never_briefed(&log, &err);
    }

    /// A handed dispatch of [`PACKET`] as claude@, which must refuse; its
    /// refusal, whole.
    async fn handed_dispatch_refusal(base: &str) -> String {
        match dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            base,
            &repo(),
            PACKET,
            None,
            None,
            &Overrides::default(),
            false,
            "claude@algedonic.dev",
            "emp-david",
            "boss-dev-0",
            BriefSource::Handed {
                prompt: "p",
                session: None,
            },
        )
        .await
        {
            Ok(_) => panic!("a run whose building nobody holds was handed over"),
            Err(e) => format!("{e:#}"),
        }
    }

    /// The refusal names the run and the claimed step, promises no
    /// retired matchmaker, sends no assignment, and never opens Building.
    fn assert_placed_with_nobody_and_never_briefed(log: &Log, err: &str) {
        assert!(err.contains(&RUN[..8]), "names the run: {err}");
        assert!(err.contains("`build`"), "names the claimed step: {err}");
        assert!(!err.contains("dispatcher service"), "{err}");
        let calls = log.calls.lock().unwrap().clone();
        assert!(
            !calls
                .iter()
                .any(|(m, _, b)| m == "PUT" && b.get("assignee_id").is_some()),
            "{calls:?}"
        );
        assert!(
            !calls.iter().any(|(m, p, b)| m == "PUT"
                && p.ends_with("/steps/run-briefed")
                && b["status"] == "completed"),
            "{calls:?}"
        );
    }

    /// What [`half_open_stub`] sends in place of a write it would keep:
    /// asked first of every request, and an answer it gives is sent with
    /// NOTHING stored — a failure, or a write that answered and was lost.
    pub(crate) type Fault = fn(&str, &str, &Value) -> Option<(&'static str, String)>;

    fn step_mut<'a>(job: &'a mut Value, sid: &str) -> Option<&'a mut Value> {
        job["steps"]
            .as_array_mut()?
            .iter_mut()
            .find(|s| s["id"] == sid)
    }

    /// The merge door's semantics: each key lands, a null deletes.
    fn merge_into(target: &mut Value, body: &Value) {
        if let (Some(md), Some(sent)) = (target.as_object_mut(), body.as_object()) {
            for (k, v) in sent {
                if v.is_null() {
                    md.remove(k);
                } else {
                    md.insert(k.clone(), v.clone());
                }
            }
        }
    }

    /// The step PUT's status-and-assignee body, as stored.
    fn put_into(step: &mut Value, body: &Value) {
        for key in ["status", "assignee_id"] {
            if let Some(v) = body.get(key) {
                step[key] = v.clone();
            }
        }
    }

    /// THE HALF-OPEN WINDOW's jobs API (backlog f8bed383). A
    /// [`keeping_stub`] that keeps the PACKET too — its claim (holder:
    /// the `claimed_for` nominee, else the dispatching login's registered
    /// id), its merge door and its step PUT — and files a run carrying
    /// the `refused` terminal the agent-run row declares. Completing that
    /// terminal closes the run and skips every step still open, as the
    /// jobs API's abort-from-any-state does (fd0f92ae). Returns the base,
    /// the log, the packet and the run.
    pub(crate) async fn half_open_stub(
        row: Value,
        fault: Fault,
    ) -> (String, Log, Arc<Mutex<Value>>, Arc<Mutex<Option<Value>>>) {
        half_open_stub_with_building(row, fault, json!({ "authority_role": "platform-admin" }))
            .await
    }

    /// [`half_open_stub`] whose filed run's `building` carries `building`
    /// as its metadata — a run that declares a worker receipt, whose
    /// building `boss dispatch` claims before it prints (backlog 587f395a).
    pub(crate) async fn half_open_stub_with_building(
        row: Value,
        fault: Fault,
        building: Value,
    ) -> (String, Log, Arc<Mutex<Value>>, Arc<Mutex<Option<Value>>>) {
        let packet = Arc::new(Mutex::new(packet_without_projection()));
        let run: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        let (kept, filed_run) = (packet.clone(), run.clone());
        let agents = live_agents();
        let (base, log) = serve(move |method, path, target, body| {
            if let Some(answer) = fault(method, path, body) {
                return answer;
            }
            let packet_step = format!("/api/jobs/{PACKET}/steps/");
            let run_step = format!("/api/jobs/{RUN}/steps/");
            match (method, path) {
                ("GET", "/api/jobs/assignments") => no_urgent_work(),
                ("GET", "/api/agents") => ("200 OK", agents.to_string()),
                ("GET", "/api/tenant/edit-level") => {
                    ("200 OK", json!({ "edit_level": null }).to_string())
                }
                ("GET", "/api/jobs") => ("200 OK", json!({ "data": [], "total": 0 }).to_string()),
                ("GET", "/api/workflows/backlog-item") => ("200 OK", row.to_string()),
                ("GET", p) if p == format!("/api/jobs/{PACKET}") => {
                    ("200 OK", kept.lock().unwrap().to_string())
                }
                ("POST", p) if p.starts_with(&packet_step) && p.ends_with("/claim") => {
                    let sid = p[packet_step.len()..].trim_end_matches("/claim");
                    let holder = target
                        .split_once("claimed_for=")
                        .map_or("agent-claude", |(_, v)| v.split('&').next().unwrap_or(""));
                    let mut guard = kept.lock().unwrap();
                    match step_mut(&mut guard, sid).filter(|s| s["status"] == "ready") {
                        Some(s) => {
                            s["status"] = json!("active");
                            s["assignee_id"] = json!(holder);
                            // The claim door's own drop (44e1e770 C3).
                            s["metadata"] =
                                boss_jobs::held_for_resources::without(&s["metadata"]);
                            ("200 OK", s.to_string())
                        }
                        None => ("409 Conflict", json!({ "error": "not claimable" }).to_string()),
                    }
                }
                ("PATCH", p) if p.starts_with(&packet_step) => {
                    let sid = p[packet_step.len()..].trim_end_matches("/metadata");
                    if let Some(s) = step_mut(&mut kept.lock().unwrap(), sid) {
                        merge_into(&mut s["metadata"], body);
                    }
                    ("204 No Content", String::new())
                }
                ("PUT", p) if p.starts_with(&packet_step) => {
                    if body.get("metadata").is_some() {
                        return run_step_put(body);
                    }
                    if let Some(s) = step_mut(&mut kept.lock().unwrap(), &p[packet_step.len()..]) {
                        put_into(s, body);
                    }
                    ("204 No Content", String::new())
                }
                ("POST", "/api/jobs") => {
                    let mut filed = body.clone();
                    filed["id"] = json!(RUN);
                    filed["status"] = json!("open");
                    filed["steps"] = json!([
                        { "id": "run-claimed", "spec_slug": "claimed", "status": "completed", "metadata": {} },
                        { "id": "run-briefed", "spec_slug": "briefed", "status": "ready",
                          "metadata": { "authority_role": "platform-admin" } },
                        { "id": "run-building", "spec_slug": "building", "status": "pending",
                          "metadata": building.clone() },
                        { "id": "run-refused", "spec_slug": "refused", "status": "pending",
                          "metadata": { "outcome_kind": "aborted" } },
                    ]);
                    *filed_run.lock().unwrap() = Some(filed);
                    ("201 Created", json!({ "id": RUN }).to_string())
                }
                ("GET", p) if p == format!("/api/jobs/{RUN}") => {
                    match filed_run.lock().unwrap().clone() {
                        Some(r) => ("200 OK", r.to_string()),
                        None => ("404 Not Found", "no such job".into()),
                    }
                }
                ("PATCH", p) if p == format!("/api/jobs/{RUN}/metadata") => {
                    if let Some(filed) = filed_run.lock().unwrap().as_mut() {
                        merge_into(&mut filed["metadata"], body);
                    }
                    ("204 No Content", String::new())
                }
                ("PATCH", p) if p.starts_with(&run_step) => {
                    stub_merge(&filed_run, RUN, p, body);
                    ("204 No Content", String::new())
                }
                ("PUT", p) if p.starts_with(&run_step) => {
                    if body.get("metadata").is_some() {
                        return run_step_put(body);
                    }
                    let sid = &p[run_step.len()..];
                    let mut guard = filed_run.lock().unwrap();
                    let Some(filed) = guard.as_mut() else {
                        return ("404 Not Found", "no such job".into());
                    };
                    if let Some(s) = step_mut(filed, sid) {
                        put_into(s, body);
                    }
                    if body["status"] == "completed" {
                        let steps = filed["steps"].as_array_mut().unwrap();
                        match sid {
                            "run-briefed" => {
                                for s in steps.iter_mut().filter(|s| s["id"] == "run-building") {
                                    s["status"] = json!("ready");
                                }
                            }
                            "run-refused" => {
                                for s in steps.iter_mut().filter(|s| {
                                    matches!(s["status"].as_str(), Some("pending" | "ready" | "active"))
                                }) {
                                    s["status"] = json!("skipped");
                                }
                                filed["status"] = json!("closed");
                            }
                            _ => {}
                        }
                    }
                    ("204 No Content", String::new())
                }
                _ => ("404 Not Found", format!("unstubbed {method} {target}")),
            }
        })
        .await;
        (base, log, packet, run)
    }

    /// The run a refused hand-over left: ENDED on its `refused` terminal,
    /// the reason on its own packet, nothing opened past `briefed`.
    pub(crate) fn assert_ended(run: &Value, cause: &str) {
        let step = |slug: &str| {
            crate::envelope::steps(run)
                .into_iter()
                .find(|s| s["spec_slug"] == slug)
                .cloned()
                .unwrap()
        };
        assert_eq!(step("refused")["status"], "completed", "{run:#}");
        assert_eq!(run["status"], "closed", "{run:#}");
        assert_ne!(step("briefed")["status"], "completed", "never briefed");
        assert_ne!(step("building")["status"], "completed", "never built");
        let why = run["metadata"]["ended_at_dispatch"]["why"]
            .as_str()
            .unwrap_or_default();
        assert!(why.contains(cause), "the run says why: {why:?}");
    }

    /// The work step a refused hand-over left: READY, nobody's, no run
    /// edge, and the release on the record naming the run it came from.
    pub(crate) fn assert_released(packet: &Value) {
        let step = &packet["steps"][1];
        assert_eq!(step["status"], "ready", "{step:#}");
        assert!(step["assignee_id"].as_str().is_none(), "{step:#}");
        assert!(step["metadata"].get("agent_run").is_none(), "{step:#}");
        assert_eq!(step["metadata"]["released"]["from_run"], RUN, "{step:#}");
        assert!(
            step["metadata"]["released"]["why"]
                .as_str()
                .is_some_and(|w| !w.is_empty()),
            "{step:#}"
        );
    }

    async fn dispatch_rendered(base: &str) -> Result<Dispatched> {
        dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            base,
            &repo(),
            PACKET,
            None,
            None,
            &Overrides::default(),
            false,
            "claude@algedonic.dev",
            "emp-david",
            "boss-dev-0",
            BriefSource::Rendered,
        )
        .await
    }

    /// A RUN NOBODY WAS HANDED IS ENDED, AND ITS CLAIM RELEASED (backlog
    /// f8bed383, residue N9 of review b149c579). Between the run's create
    /// and its prompt, every refusal returned Err and left the work step
    /// claimed and the run open at `briefed`, with `building` PENDING —
    /// and no rule ages a pending `building` or a `briefed` (the silence
    /// clock reads only an open one), so the machine never ended either.
    /// Measured here on a printed-prompt dispatch, through the run-edge
    /// write: the same shape as the launch's building placement.
    #[tokio::test]
    async fn a_run_whose_edge_cannot_be_written_is_ended_and_its_claim_released() {
        let (base, _log, packet, run) = half_open_stub(row_with_block(), |m, p, b| {
            (m == "PATCH" && p.ends_with("/steps/s-build/metadata") && b.get("released").is_none())
                .then(|| ("500 Internal Server Error", "the edge write failed".into()))
        })
        .await;
        let err = dispatch_rendered(&base).await.expect_err("refused");
        let text = format!("{err:#}");
        assert!(
            text.contains("writing the run edge"),
            "the cause stands: {text}"
        );
        assert!(
            text.contains("ENDED") && text.contains("RELEASED"),
            "{text}"
        );
        assert_ended(
            &run.lock().unwrap().clone().unwrap(),
            "writing the run edge",
        );
        assert_released(&packet.lock().unwrap());
    }

    /// A PRINTED DISPATCH'S `briefed` REFUSAL NOW COMES BEFORE THE PRINT,
    /// so it ends the run and releases the claim (backlog 587f395a). It
    /// came after the prompt was out, which kept the run open to be
    /// finished (e381689d, deba68e8) — the half-made run this car removes:
    /// the prompt is printed last, after every write that can refuse.
    #[tokio::test]
    async fn a_printed_dispatchs_briefed_refusal_ends_the_run_before_any_prompt_is_printed() {
        let (base, _log, packet, run) = half_open_stub(row_with_block(), |m, p, _| {
            (m == "PATCH" && p.ends_with("/steps/run-briefed/metadata"))
                .then(|| ("204 No Content", String::new()))
        })
        .await;
        let err = dispatch_rendered(&base).await.expect_err("refused");
        let text = format!("{err:#}");
        assert!(text.contains("does not hold"), "{text}");
        assert!(text.contains("ENDED"), "{text}");
        assert!(
            !text.contains("To finish this run"),
            "an ENDED run is owed no finishing advice (f843a0c9): {text}"
        );
        assert_ended(&run.lock().unwrap().clone().unwrap(), "does not hold");
        assert_released(&packet.lock().unwrap());
    }

    /// A REFUSED `building` CLAIM ENDS THE RUN WITH NOTHING PRINTED
    /// (backlog 587f395a, allocation item 1 of design 012822ea). Measured
    /// on 3a7be357: `building` was claimed only at the worker's
    /// `--started`, after the run was filed and its prompt printed, so a
    /// pool exhausted there left a run nobody could start, its source step
    /// claimed. Now the verb claims `building` itself before the print; a
    /// refusal returns naming the pool, with no place in a line (3425caf6),
    /// the run is ENDED on its `refused` terminal and the work step
    /// RELEASED, each read back — no run is left open.
    #[tokio::test]
    async fn a_refused_building_claim_ends_the_run_with_no_prompt_printed() {
        let (base, log, packet, run) = half_open_stub_with_building(
            row_with_block(),
            |m, p, _| {
                (m == "POST" && p == format!("/api/jobs/{RUN}/steps/run-building/claim")).then(|| {
                    (
                        "409 Conflict",
                        json!({
                            "error": "resource claim refused",
                            "waiting_on": {"pool": "robots:opus", "reason": "capacity-exhausted", "observed": []},
                            "queued": {"pool": "robots:opus", "position": 2, "waiting": 3, "state": "queued"},
                            "held_for_resources": {"pool": "robots:opus", "needs": "1", "asked_of": "algedonic"},
                        })
                        .to_string(),
                    )
                })
            },
            json!({ "authority_role": "platform-admin",
                    "worker_start_expectation": { "schema": 1, "minutes": 15 } }),
        )
        .await;
        let err = dispatch_rendered(&base).await.expect_err("refused");
        let text = format!("{err:#}");
        assert!(
            text.contains("pool robots:opus is exhausted")
                && text.contains("keeps no place in a line")
                && !text.contains("queued at position"),
            "the refusal names the pool and claims no place its ended run cannot keep: {text}"
        );
        assert!(text.contains("ENDED"), "{text}");
        let calls = log.calls.lock().unwrap().clone();
        assert!(
            calls
                .iter()
                .any(|(m, p, _)| m == "POST" && p.ends_with("/steps/run-building/claim")),
            "the verb asked the claim door for building itself"
        );
        let run = run.lock().unwrap().clone().unwrap();
        let step = |slug: &str| {
            crate::envelope::steps(&run)
                .into_iter()
                .find(|s| s["spec_slug"] == slug)
                .cloned()
                .unwrap()
        };
        assert_eq!(step("refused")["status"], "completed", "{run:#}");
        assert_eq!(run["status"], "closed", "no run is left open: {run:#}");
        assert_ne!(
            step("building")["status"],
            "active",
            "nobody holds building"
        );
        assert!(
            run["metadata"]["ended_at_dispatch"]["why"]
                .as_str()
                .is_some_and(|w| w.contains("exhausted")),
            "the run says why: {run:#}"
        );
        let packet = packet.lock().unwrap();
        assert_released(&packet);
        let held = &packet["steps"][1]["metadata"]["held_for_resources"];
        assert_eq!(held["pool"], "robots:opus", "{packet:#}");
        assert_eq!(held["needs"], "1", "{packet:#}");
        assert_eq!(held["asked_of"], "algedonic", "{packet:#}");
        assert!(held["since"].is_string(), "{packet:#}");
    }

    /// A RETRY REFUSED BY THE SAME POOL CHANGES NOTHING ABOUT THE WAIT
    /// (design 44e1e770 C3): the record reads back as it stood, its first
    /// instant kept, and the refusal sent the work step exactly the writes
    /// it sent for a claim that was refused for any other reason — the
    /// record rides the release's merge and adds none.
    #[tokio::test]
    async fn a_retried_capacity_refusal_keeps_the_record_and_adds_no_write() {
        const CLAIM: &str = "/steps/run-building/claim";
        let refused = |door: Fault| async move {
            let (base, log, packet, _run) = half_open_stub_with_building(
                row_with_block(),
                door,
                json!({ "authority_role": "platform-admin",
                        "worker_start_expectation": { "schema": 1, "minutes": 15 } }),
            )
            .await;
            packet.lock().unwrap()["steps"][1]["metadata"]["held_for_resources"] = json!({
                "pool": "host:w-1", "needs": "2.5", "asked_of": "engineering",
                "since": "2026-12-01T01:00:00Z",
            });
            let err = dispatch_rendered(&base).await.expect_err("refused");
            let writes = log
                .calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(m, p, _)| m != "GET" && p.starts_with(&format!("/api/jobs/{PACKET}")))
                .map(|(m, p, _)| format!("{m} {p}"))
                .collect::<Vec<_>>();
            let packet = packet.lock().unwrap().clone();
            assert_released(&packet);
            let held = packet["steps"][1]["metadata"]
                .get("held_for_resources")
                .cloned();
            (held, writes, format!("{err:#}"))
        };
        let (held, writes, said) = refused(|m, p, _| {
            (m == "POST" && p.ends_with(CLAIM)).then(|| {
                (
                    "409 Conflict",
                    json!({
                        "error": "resource claim refused",
                        "queued": {"pool": "host:w-1", "position": 1, "waiting": 1, "state": "queued"},
                        "held_for_resources": {"pool": "host:w-1", "needs": "2.5", "asked_of": "engineering"},
                    })
                    .to_string(),
                )
            })
        })
        .await;
        assert_eq!(
            held,
            Some(json!({
                "pool": "host:w-1", "needs": "2.5", "asked_of": "engineering",
                "since": "2026-12-01T01:00:00Z",
            })),
            "the same refusal records the same value"
        );
        assert!(said.contains("the step says what it is held for"), "{said}");
        let (cleared, other, _) = refused(|m, p, _| {
            (m == "POST" && p.ends_with(CLAIM)).then(|| {
                (
                    "409 Conflict",
                    json!({ "holder": "x", "status": "ready" }).to_string(),
                )
            })
        })
        .await;
        assert_eq!(
            cleared, None,
            "the claim dropped the record, and a refusal that names no need writes none"
        );
        assert_eq!(writes, other, "the record adds no write of its own");
    }

    /// The `building` claim's refusal, worded from the door's own body.
    #[test]
    fn a_building_refusal_names_the_pool_and_no_place_or_only_the_refusal() {
        let queued = json!({"queued": {"pool": "vcpu", "position": 1, "waiting": 1}});
        let said = building_refusal("12345678-abcd", "agent-claude", &queued);
        assert!(
            said.contains("pool vcpu is exhausted")
                && said.contains("This run keeps no place in a line")
                && !said.contains("position"),
            "{said}"
        );
        // A queued claim says it is a queue and what to do meanwhile
        // (backlog a3bb1743: the factory read this line as a policy
        // refusal and stopped for hours while slots stood free). It is a
        // sentence of its own, so it starts with a capital (dfc9884e).
        let line = building_refusal("12345678-abcd", "agent-claude", &queued);
        assert!(
            line.contains("(design 3425caf6). A capacity refusal is a queue, not a policy refusal")
                && line.contains("take other ready work")
                && line.contains("dispatch this again on a later turn"),
            "{line}"
        );
        let other = building_refusal("12345678-abcd", "agent-claude", &json!({"holder": "x"}));
        assert!(other.contains("was refused for agent-claude"), "{other}");
        assert!(!other.contains("queued"), "{other}");
        assert!(
            !other.contains("a queue"),
            "only an exhausted pool queues: {other}"
        );
        // A station share's refusal carries the door's sentence, so the
        // dispatcher reads the host's numbers here (backlog 5608c1a2).
        let host = json!({"queued": {"pool": "host:w-1", "position": 1, "waiting": 1},
            "why": "host:w-1 exhausted: 28 allocated to engineering, 12 to gates, 16 floating"});
        assert!(
            building_refusal("12345678-abcd", "agent-claude", &host)
                .contains("pool host:w-1 is exhausted (host:w-1 exhausted: 28 allocated to engineering, 12 to gates, 16 floating)"),
            "{}",
            building_refusal("12345678-abcd", "agent-claude", &host)
        );
    }

    /// The run a step's edge names in the open-run tests below: OPEN,
    /// its building active — the shape of d659981f on 68a8726e, which
    /// four later dispatches each filed a second run beside (883936f1).
    const OPEN_RUN: &str = "d659981f-0000-4000-8000-000000000002";
    /// A run the edge names that has reached a terminal — what a red
    /// gate leaves (agent-run-is-refused-on-gate-red) before the fresh
    /// run a red restarts as.
    const CLOSED_RUN: &str = "88147400-0000-4000-8000-000000000003";

    fn edge_run(id: &str, status: &str, building: &str) -> Value {
        json!({ "id": id, "kind": "agent-run", "status": status,
                "metadata": { "packet": PACKET, "step": "build", "agent": "claude@algedonic.dev" },
                "steps": [ { "id": "b", "spec_slug": "building", "status": building,
                             "assignee_id": "agent-claude", "metadata": {} } ] })
    }

    /// The packet's `build` as a step a run already executes: ACTIVE,
    /// held by agent-claude, its edge naming `run`.
    fn carrying(packet: &Mutex<Value>, run: &str, status: &str) {
        let step = &mut packet.lock().unwrap()["steps"][1];
        step["status"] = json!(status);
        if status == "active" {
            step["assignee_id"] = json!("agent-claude");
        }
        step["metadata"]["agent_run"] = json!(run);
    }

    fn asked(log: &Log, method: &str, suffix: &str) -> bool {
        log.calls
            .lock()
            .unwrap()
            .iter()
            .any(|(m, p, _)| m == method && p.ends_with(suffix))
    }

    /// A DISPATCH ONTO A STEP THAT ALREADY CARRIES AN OPEN RUN IS
    /// REFUSED, NAMING THAT RUN, WITH NOTHING CLAIMED OR FILED (backlog
    /// 883936f1; 47287631, 2f992323). Measured 2026-11-09 06:01-07:25Z:
    /// four `boss dispatch 68a8726e` calls each opened a run (0f01b567,
    /// ae2956a3, 823da70d, 34a98d2f) on a `build` whose edge already named
    /// OPEN run d659981f — the claim door admits its holder's re-claim of
    /// an ACTIVE step, as this stub's claim does — and every run's
    /// building took a robots:opus slot. A second run also moves the edge
    /// off the first, so the first run's queued gate can never claim its
    /// source again (2f992323).
    #[tokio::test]
    async fn a_dispatch_onto_a_step_whose_run_is_open_is_refused_naming_it() {
        let (base, log, packet, run) = half_open_stub(row_with_block(), |m, p, _| match (m, p) {
            ("GET", p) if p == format!("/api/jobs/{OPEN_RUN}") => {
                Some(("200 OK", edge_run(OPEN_RUN, "open", "active").to_string()))
            }
            // The live door: the holder's re-claim of its ACTIVE step is
            // admitted (receipt status `active`, measured on 0f01b567).
            ("POST", p) if p.ends_with("/steps/s-build/claim") => Some((
                "200 OK",
                json!({ "id": "s-build", "spec_slug": "build", "status": "active",
                        "assignee_id": "agent-claude",
                        "metadata": { "agent_run": OPEN_RUN } })
                .to_string(),
            )),
            _ => None,
        })
        .await;
        carrying(&packet, OPEN_RUN, "active");
        let err = dispatch_rendered(&base).await.expect_err("refused");
        let text = format!("{err:#}");
        assert!(
            text.contains(OPEN_RUN) && text.contains("OPEN"),
            "the refusal names the open run: {text}"
        );
        assert!(
            text.contains(&format!("boss step complete {OPEN_RUN} --step building")),
            "and the act that ends it when it is dead: {text}"
        );
        assert!(!asked(&log, "POST", "/claim"), "nothing claimed");
        assert!(run.lock().unwrap().is_none(), "no run filed");
        let step = packet.lock().unwrap()["steps"][1].clone();
        assert_eq!(step["status"], "active", "left as found: {step:#}");
        assert_eq!(step["metadata"]["agent_run"], OPEN_RUN, "{step:#}");
    }

    #[tokio::test]
    async fn a_handed_run_refuses_redispatch_without_blocking_other_work() {
        let (base, log, packet, filed) = half_open_stub(row_with_block(), |m, p, _| {
            (m == "GET" && p == format!("/api/jobs/{OPEN_RUN}")).then(|| {
                let mut handed = edge_run(OPEN_RUN, "open", "completed");
                handed["steps"][0]["metadata"] = json!({"result": "handed"});
                handed["steps"].as_array_mut().unwrap().push(json!({
                    "spec_slug": "verdict", "status": "ready", "metadata": {}
                }));
                ("200 OK", handed.to_string())
            })
        })
        .await;
        carrying(&packet, OPEN_RUN, "active");

        let err = dispatch_rendered(&base)
            .await
            .expect_err("same step refused");
        let text = format!("{err:#}");
        assert!(text.contains(OPEN_RUN), "{text}");
        assert!(text.contains("waiting on its gate verdict"), "{text}");
        assert!(text.contains("other eligible work"), "{text}");
        assert!(!text.contains("boss step complete"), "{text}");
        assert!(!asked(&log, "POST", "/claim"), "nothing claimed");
        assert!(filed.lock().unwrap().is_none(), "no run filed");
        assert_eq!(
            packet.lock().unwrap()["steps"][1]["metadata"]["agent_run"],
            OPEN_RUN
        );
    }

    /// A STEP WHOSE RUN HAS ENDED IS DISPATCHED AS BEFORE. A red gate ends
    /// its run `refused` and a red restarts as a FRESH run on the same
    /// step, so the door reads the run and refuses only an OPEN one — it
    /// must not refuse the restart (883936f1).
    #[tokio::test]
    async fn a_step_whose_run_has_ended_is_dispatched_as_before() {
        let (base, log, packet, run) = half_open_stub(row_with_block(), |m, p, _| {
            (m == "GET" && p == format!("/api/jobs/{CLOSED_RUN}")).then(|| {
                (
                    "200 OK",
                    edge_run(CLOSED_RUN, "closed", "completed").to_string(),
                )
            })
        })
        .await;
        carrying(&packet, CLOSED_RUN, "ready");
        let dispatched = dispatch_rendered(&base).await.expect("dispatched");
        assert_eq!(dispatched.run_id, RUN);
        assert!(asked(&log, "GET", CLOSED_RUN), "the door read the run");
        assert_eq!(run.lock().unwrap().clone().unwrap()["status"], "open");
    }

    /// A RUN THE STEP NAMES THAT WILL NOT READ IS NOT AN ABSENT RUN (no
    /// evidence is not a pass): the dispatch is refused naming it, with
    /// nothing claimed or filed, and the refusal says how a stale edge is
    /// cleared (883936f1).
    #[tokio::test]
    async fn a_run_the_step_names_that_will_not_read_refuses_the_dispatch() {
        let (base, log, packet, run) = half_open_stub(row_with_block(), |m, p, _| {
            (m == "GET" && p == format!("/api/jobs/{OPEN_RUN}"))
                .then(|| ("503 Service Unavailable", "unavailable".into()))
        })
        .await;
        carrying(&packet, OPEN_RUN, "ready");
        let err = dispatch_rendered(&base).await.expect_err("refused");
        let text = format!("{err:#}");
        assert!(text.contains(OPEN_RUN), "{text}");
        assert!(text.contains("could not read"), "{text}");
        assert!(!asked(&log, "POST", "/claim"), "nothing claimed");
        assert!(run.lock().unwrap().is_none(), "no run filed");
    }

    /// The API hides an existing run outside the caller's scope with 404.
    /// Reading its source packet does not establish absence of that run.
    #[tokio::test]
    async fn a_scope_hidden_run_refuses_before_claiming_or_filing() {
        let (base, log, packet, run) = half_open_stub(row_with_block(), |m, p, _| {
            (m == "GET" && p == format!("/api/jobs/{OPEN_RUN}"))
                .then(|| ("404 Not Found", "job not found".into()))
        })
        .await;
        carrying(&packet, OPEN_RUN, "ready");
        let err = dispatch_rendered(&base)
            .await
            .expect_err("scope-hidden run refuses");
        let text = format!("{err:#}");
        assert!(
            text.contains(OPEN_RUN) && text.contains("could not read"),
            "{text}"
        );
        assert!(!asked(&log, "POST", "/claim"), "nothing claimed");
        assert!(run.lock().unwrap().is_none(), "no run filed");
    }

    #[test]
    fn a_cancelled_run_is_terminal() {
        assert!(
            open_run_refusal(PACKET, "build", &edge_run(OPEN_RUN, "cancelled", "active")).is_none()
        );
    }

    #[test]
    fn a_draft_or_unknown_run_refuses_with_truthful_release_advice() {
        for status in ["draft", "unknown"] {
            let why =
                open_run_refusal(PACKET, "build", &edge_run(OPEN_RUN, status, "pending")).unwrap();
            assert!(why.contains(status), "{why}");
            assert!(why.contains("boss step release"), "{why}");
            assert!(
                !why.contains("which is OPEN") && !why.contains("boss step complete"),
                "{why}"
            );
        }
    }

    /// A REFUSAL AFTER THE CLAIM AND BEFORE ANY RUN IS FILED HANDS THE
    /// CLAIM BACK (883936f1; the before-the-run half 130ecb26 noted). The
    /// window between the claim and the run's create — the brief render,
    /// the retention, the create itself — returned "needs releasing" and
    /// left the step held with no run to age it. A printed dispatch that
    /// made the claim from READY now releases it the way `boss step
    /// release` does, read back, and says so.
    #[tokio::test]
    async fn a_refusal_before_any_run_is_filed_releases_the_claim() {
        let (base, _log, packet, run) = half_open_stub(row_with_block(), |m, p, _| {
            (m == "POST" && p == "/api/jobs")
                .then(|| ("500 Internal Server Error", "the create failed".into()))
        })
        .await;
        let err = dispatch_rendered(&base).await.expect_err("refused");
        let text = format!("{err:#}");
        assert!(
            text.contains("the create failed"),
            "the cause stands: {text}"
        );
        assert!(text.contains("RELEASED"), "{text}");
        assert!(!text.contains("needs releasing"), "{text}");
        assert!(run.lock().unwrap().is_none(), "no run filed");
        let step = packet.lock().unwrap()["steps"][1].clone();
        assert_eq!(step["status"], "ready", "{step:#}");
        assert!(step["assignee_id"].as_str().is_none(), "{step:#}");
        assert!(
            step["metadata"]["released"]["why"]
                .as_str()
                .is_some_and(|w| w.contains("no run was filed")),
            "{step:#}"
        );
        assert_eq!(
            step["metadata"]["released"]["from_run"],
            Value::Null,
            "no run to name: {step:#}"
        );
    }

    /// The same window on a HANDED prompt releases nothing HERE: the
    /// claim goes back to the hook as a [`HandedRefusal`], which hands it
    /// back only after its deny (design 11b9d856, backlog 63639424) — and
    /// the refusal still says, by command, what is left held.
    #[tokio::test]
    async fn a_handed_refusal_before_any_run_is_filed_names_the_claim_left_held() {
        let (base, _log, packet, _run) = half_open_stub(row_with_block(), |m, p, _| {
            (m == "POST" && p == "/api/jobs")
                .then(|| ("500 Internal Server Error", "the create failed".into()))
        })
        .await;
        let err = dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            None,
            None,
            &Overrides::default(),
            false,
            "claude@algedonic.dev",
            "emp-david",
            "boss-dev-0",
            BriefSource::Handed {
                prompt: "p",
                session: None,
            },
        )
        .await
        .expect_err("refused");
        let text = format!("{err:#}");
        assert!(
            text.contains(&format!("boss step release {} --step build", &PACKET[..8])),
            "{text}"
        );
        let refused = err
            .downcast_ref::<HandedRefusal>()
            .expect("the hook's handle");
        assert_eq!(refused.run_id(), None, "{text}");
        assert_eq!(packet.lock().unwrap()["steps"][1]["status"], "active");
    }

    /// NOTHING AFTER THE CLAIM CAN PANIC ON A CLOSED STDOUT OR STDERR
    /// (backlog 7fd39d1b). `eprintln!` and `print!` panic when the write
    /// fails, and a panic between the claim and the hand-over exits 101
    /// with the step claimed and the run open — a refusal nothing ends.
    /// The launcher's lines already go through `say!` (N19 of review
    /// b149c579); these are the functions of the claimed window here.
    #[test]
    fn the_claimed_window_writes_nothing_that_can_panic() {
        let source = include_str!("dispatch.rs");
        for f in ["async fn hand_over<", "async fn claim_building<"] {
            let start = source.find(f).expect(f);
            let end = start + source[start..].find("\n}\n").expect("the fn ends");
            let body = &source[start..end];
            for panicky in ["eprintln!", "print!(", "println!"] {
                assert!(!body.contains(panicky), "{f} writes with {panicky}");
            }
        }
    }

    /// A HANDED PROMPT'S REFUSAL ENDS NOTHING AND RELEASES NOTHING HERE
    /// (backlog 0f4e332e, review a6a66af7 of car a8248f7a). The cleanup
    /// above runs at once only for `BriefSource::Rendered`: released
    /// before the hook's deny, the step could be handed to a second
    /// builder while the agent the Agent call starts works it — the
    /// double build the reclaim rule warns of. Dropping that half of the
    /// guard left all 160 dispatch tests green; this is the pin. The same
    /// refusal as the Rendered test above (the run-edge write fails), on
    /// the Handed path: the cause stands, the run stays open with its
    /// `refused` terminal unreached, and the work step stays ACTIVE with
    /// the holder its claim gave it — returned to the hook as a
    /// [`HandedRefusal`], which denies the call and only then ends and
    /// releases them (design 11b9d856, backlog 63639424; the hook's own
    /// tests in `dispatch_hook.rs` pin that order).
    #[tokio::test]
    async fn a_handed_prompts_refusal_neither_ends_the_run_nor_releases_the_claim() {
        let (base, _log, packet, run) = half_open_stub(row_with_block(), |m, p, b| {
            (m == "PATCH" && p.ends_with("/steps/s-build/metadata") && b.get("released").is_none())
                .then(|| ("500 Internal Server Error", "the edge write failed".into()))
        })
        .await;
        let err = dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            None,
            None,
            &Overrides::default(),
            false,
            "claude@algedonic.dev",
            "emp-david",
            "boss-dev-0",
            BriefSource::Handed {
                prompt: "p",
                session: None,
            },
        )
        .await
        .expect_err("refused");
        let text = format!("{err:#}");
        assert!(
            text.contains("writing the run edge"),
            "the cause stands: {text}"
        );
        assert!(
            !text.contains("ENDED") && !text.contains("RELEASED"),
            "{text}"
        );
        let refused = err
            .downcast_ref::<HandedRefusal>()
            .expect("the hook's handle");
        assert_eq!(refused.run_id(), Some(RUN), "{text}");
        let run = run.lock().unwrap().clone().unwrap();
        assert_eq!(run["status"], "open", "not ended: {run:#}");
        assert_eq!(run["steps"][3]["status"], "pending", "not ended: {run:#}");
        let packet = packet.lock().unwrap().clone();
        let step = &packet["steps"][1];
        assert_eq!(step["status"], "active", "still claimed: {step:#}");
        assert_eq!(step["assignee_id"], "agent-claude", "its holder: {step:#}");
        assert!(step["metadata"].get("released").is_none(), "{step:#}");
    }

    /// A HAND-OVER THAT CANNOT BE UNDONE SAYS WHAT IS LEFT, BY COMMAND.
    /// The cause of the refusal is often the jobs API itself, so the
    /// writes that end the run and release the step can fail too: each
    /// that did not read back is named with the command that finishes it.
    #[tokio::test]
    async fn an_end_and_release_that_fail_name_the_commands_left_by_hand() {
        let (base, _log, packet, run) = half_open_stub(row_with_block(), |m, p, b| {
            let edge = m == "PATCH"
                && p.ends_with("/steps/s-build/metadata")
                && b.get("released").is_none();
            let end = m == "PUT" && p.ends_with("/steps/run-refused");
            let release = m == "PUT" && p.ends_with("/steps/s-build");
            (edge || end || release).then(|| ("500 Internal Server Error", "unavailable".into()))
        })
        .await;
        let err = dispatch_rendered(&base).await.expect_err("refused");
        let text = format!("{err:#}");
        assert!(
            text.contains(&format!("boss step complete {RUN} --step refused")),
            "{text}"
        );
        assert!(
            text.contains(&format!(
                "boss step release {} --step build --why",
                &PACKET[..8]
            )),
            "{text}"
        );
        assert_eq!(
            run.lock().unwrap().clone().unwrap()["status"],
            "open",
            "the stub kept nothing it refused"
        );
        assert_eq!(packet.lock().unwrap()["steps"][1]["status"], "active");
    }

    /// A STEP ANOTHER HAND MOVED IS LEFT AS FOUND. The release frees only
    /// the claim this dispatch made — active, the receipt's holder, no
    /// other run's edge — because freeing anyone else's is the double
    /// build the reclaim rule's header warns of. Nothing is written.
    #[tokio::test]
    async fn a_step_another_hand_moved_is_left_as_found() {
        let left = Unhanded {
            packet: PACKET,
            step_id: "s-build",
            slug: "build",
            holder: Some("agent-codex"),
            run_id: RUN,
            by: "claude@algedonic.dev",
            held: None,
        };
        for (step, said) in [
            (
                json!({ "status": "active", "assignee_id": "emp-someone", "metadata": {} }),
                "held by emp-someone",
            ),
            (
                json!({ "status": "active", "assignee_id": "agent-codex",
                        "metadata": { "agent_run": "another-run" } }),
                "names run another-run",
            ),
            (json!({ "status": "ready", "metadata": {} }), "it is ready"),
        ] {
            let mut step = step;
            step["id"] = json!("s-build");
            let packet = json!({ "id": PACKET, "steps": [step] });
            let writes = Arc::new(Mutex::new(0usize));
            let counted = writes.clone();
            let api = move |m: reqwest::Method, _: String, _: Option<Value>| {
                let (counted, packet) = (counted.clone(), packet.clone());
                async move {
                    if m != reqwest::Method::GET {
                        *counted.lock().unwrap() += 1;
                    }
                    Ok(Some(packet))
                }
            };
            let got = release_unhanded_claim(&api, &left.claimed(), Some(RUN), "why", "at").await;
            assert!(
                matches!(&got, Ok(Released::LeftAsFound(w)) if w.contains(said)),
                "{said}: {got:?}"
            );
            assert_eq!(*writes.lock().unwrap(), 0, "{said}: nothing written");
        }
    }

    pub(crate) fn repo() -> std::path::PathBuf {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .canonicalize()
            .expect("the workspace root is above this crate")
    }

    /// A packet materialised BEFORE its row declared the block — no
    /// projection on the step — the case this very packet was.
    pub(crate) fn packet_without_projection() -> Value {
        json!({
            "id": PACKET,
            "kind": "backlog-item",
            "title": "Agent controls car 2",
            "status": "open",
            "priority": "standard",
            "opened_on": "2026-09-18",
            "metadata": { "detail": "Decided as proposed, after car 1." },
            "steps": [
                { "id": "s-triage", "spec_slug": "triage", "status": "completed", "metadata": {} },
                { "id": "s-build", "spec_slug": "build", "status": "ready", "title": "Build the change",
                  "metadata": { "authority_role": "platform-admin" } },
            ],
        })
    }

    #[tokio::test]
    async fn a_native_pull_files_its_claim_without_a_second_claim_and_keeps_the_original() {
        let (base, log, packet, run) = half_open_stub(row_with_block(), |_, _, _| None).await;
        let claimed = {
            let mut packet = packet.lock().unwrap();
            let step = step_mut(&mut packet, "s-build").unwrap();
            step["job_id"] = json!(PACKET);
            step["status"] = json!("active");
            step["assignee_id"] = json!("claude@algedonic.dev");
            step.clone()
        };
        let original = serde_json::to_string_pretty(&json!({
            "version":1, "actor":"claude@algedonic.dev",
            "request_id":uuid::Uuid::new_v4(),
            "station":{"name":"company","id":"company-row"},
            "selected":{"job_id":PACKET,"step_id":"s-build"},
            "claimed_step":claimed,
        }))
        .unwrap();
        let pulled = Pulled {
            walk: json!({"station":"company", "receipt_json":original}),
            registered: None,
        };
        let result = super::dispatch_to(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            Some("build"),
            Some(&pulled),
            &Overrides::default(),
            false,
            None,
            "claude@algedonic.dev",
            "emp-david",
            "boss-dev-0",
            BriefSource::Rendered,
            None,
        )
        .await;
        assert!(
            result.is_ok(),
            "the native claim is already held: {result:?}"
        );
        assert!(!log.calls.lock().unwrap().iter().any(|(method, path, _)| {
            method == "POST" && path == &format!("/api/jobs/{PACKET}/steps/s-build/claim")
        }));
        assert_eq!(
            run.lock().unwrap().as_ref().unwrap()["metadata"]["selected_by"]["next"]["receipt_json"],
            original
        );
    }

    #[tokio::test]
    async fn a_native_pull_with_estate_sized_selection_evidence_admits_one_bounded_run() {
        use sha2::Digest;
        let (base, log, packet, run) = half_open_stub(row_with_block(), |method, path, _| {
            if method == "GET" && path == "/api/agents" {
                Some(("200 OK",json!({"total":1,"data":[{"id":"fixture-agent","display_name":"Fixture",
                    "default_model":"fixture-model","role":null,"aliases":[boss_testing::test_values::example_email()]}]}).to_string()))
            } else { None }
        }).await;
        let actor = boss_testing::test_values::example_email();
        let claimed = {
            let mut packet = packet.lock().unwrap();
            let step = step_mut(&mut packet, "s-build").unwrap();
            step["job_id"] = json!(PACKET);
            step["status"] = json!("active");
            step["assignee_id"] = json!(actor);
            step.clone()
        };
        let observed = json!({"version":1,"definitions":{"workflows":(0..77).map(|i|
            json!({"kind":format!("fixture-{i}"),"description":"complete observed protocol é\r\n".repeat(1_000)})
        ).collect::<Vec<_>>()},"pinned_protocols":[],"prepared_inputs":{}});
        let original = serde_json::to_string_pretty(&json!({
            "version":2,"actor":actor,"request_id":uuid::Uuid::new_v4(),
            "selected":{"job_id":PACKET,"step_id":"s-build"},"claimed_step":claimed,
            "owner_consumption_hash":hex::encode(sha2::Sha256::digest(boss_core::job::canonical_json_bytes(&observed))),
            "owner_consumption":observed
        })).unwrap();
        assert!(
            original.len() > crate::attach::largest_file() as usize,
            "this admission regression must exceed the existing single-file transport"
        );
        let pulled = Pulled {
            walk: json!({"station":"fixture","method":"native claim-next","receipt_json":original}),
            registered: None,
        };
        let http = crate::sor_client::machine_client().unwrap();
        let content = crate::attach::tests::store().await;
        let result = dispatch_to_with_content(
            &http,
            &base,
            &repo(),
            PACKET,
            Some("build"),
            Some(&pulled),
            &Overrides::default(),
            false,
            None,
            &actor,
            "fixture-owner",
            "fixture-host",
            BriefSource::Rendered,
            None,
            Some(&content),
            |_| bail!("this native admission fixture has no repair car"),
        )
        .await;
        assert!(
            result.is_ok(),
            "the native producer admits complete nonbrief evidence: {result:?}"
        );
        let filed = run.lock().unwrap().clone().unwrap();
        let calls = log.calls.lock().unwrap().clone();
        let creates: Vec<_> = calls
            .iter()
            .filter(|(m, p, _)| m == "POST" && p == "/api/jobs")
            .collect();
        assert_eq!(creates.len(), 1);
        let body = &creates[0].2;
        let mut inline = body.clone();
        inline["metadata"]["selected_by"]["next"]["receipt_json"] = json!(original);
        assert!(
            serde_json::to_vec(&inline).unwrap().len()
                > boss_events::outbox::MAX_STAGED_EVENT_BYTES / 2
        );
        eprintln!(
            "native producer: original_body={} create_body={} admitted_row={} original={} brief={} selection={}",
            serde_json::to_vec(&inline).unwrap().len(),
            serde_json::to_vec(body).unwrap().len(),
            serde_json::to_vec(&filed).unwrap().len(),
            original.len(),
            serde_json::to_vec(&body["metadata"]["brief"])
                .unwrap()
                .len(),
            serde_json::to_vec(&body["metadata"]["selected_by"])
                .unwrap()
                .len()
        );
        assert!(
            serde_json::to_vec(body).unwrap().len()
                <= boss_events::outbox::MAX_STAGED_EVENT_BYTES / 2
        );
        assert!(
            serde_json::to_vec(&filed).unwrap().len() < boss_events::outbox::MAX_STAGED_EVENT_BYTES
        );
        let stamp = boss_core::publisher::EventStamp::new(
            "jobs",
            boss_core::actor::ActorId::human("fixture-agent"),
        );
        let event = stamp.event("jobs.job.created", filed.clone());
        eprintln!(
            "native producer: stamped_event_bytes={}",
            serde_json::to_vec(&event).unwrap().len()
        );
        assert!(
            serde_json::to_vec(&event).unwrap().len() < boss_events::outbox::MAX_STAGED_EVENT_BYTES
        );
        assert_eq!(filed["metadata"]["claim_receipt"], claimed);
        assert!(
            !calls
                .iter()
                .any(|(m, p, _)| m == "POST" && p.ends_with("/claim"))
        );
        let (read, _) = crate::start_inputs::original_at(
            &http,
            &base,
            &content,
            &actor,
            RUN,
            &crate::start_inputs::Which::parse("selection").unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(read.as_bytes(), original.as_bytes());
    }

    fn native_empty_pull_routes(
        method: &str,
        path: &str,
        _: &Value,
    ) -> Option<(&'static str, String)> {
        match (method, path) {
            ("GET", "/api/stations") => Some(("200 OK", json!({"total":2,"data":[
                {"name":"company","id":"company-row","parent":null,"status":"active"},
                {"name":"engineering","id":"engineering-row","parent":"company-row","status":"active"}
            ]}).to_string())),
            ("GET", "/api/agents") => Some(("200 OK", json!({"total":1,"data":[{
                "id":"agent-claude","aliases":["claude@algedonic.dev"],
                "role":"platform-admin","stations":["engineering"],
                "default_model":"opus-5[1m]","model_class":"opus"
            }]}).to_string())),
            ("GET", "/api/jobs/assignments") => Some(("200 OK", json!({
                "for":{"ids":["agent-claude","claude@algedonic.dev"],"roles":["platform-admin"]},
                "data":[],"total":0
            }).to_string())),
            ("POST", "/api/stations/engineering/claim-next" | "/api/stations/company/claim-next") => Some(("204 No Content", String::new())),
            _ => None,
        }
    }

    async fn native_empty_pull_at(base: &str, station: Option<&str>) -> Result<Option<Dispatched>> {
        next_at(
            &crate::sor_client::machine_client().unwrap(),
            base,
            &repo(),
            station,
            &Overrides::default(),
            "claude@algedonic.dev",
            "emp-david",
            "boss-dev-0",
        )
        .await
    }

    #[tokio::test]
    async fn a_seated_robot_pulls_its_seat_then_the_root_through_the_native_door() {
        let (base, log, _, _) = half_open_stub(row_with_block(), native_empty_pull_routes).await;
        let answer = native_empty_pull_at(&base, None).await;
        assert!(
            matches!(answer, Ok(None)),
            "empty native queues are empty: {answer:?}"
        );
        let calls = log.calls.lock().unwrap();
        let pulled: Vec<_> = calls
            .iter()
            .filter(|(m, p, _)| m == "POST" && p.ends_with("/claim-next"))
            .map(|(_, p, _)| p.as_str())
            .collect();
        assert_eq!(
            pulled,
            vec![
                "/api/stations/engineering/claim-next",
                "/api/stations/company/claim-next"
            ]
        );
        assert!(!calls.iter().any(|(m, p, _)| m == "GET"
            && (p.ends_with("/queue") || p.starts_with("/api/jobs/assignments"))));
    }

    /// The live shape of request 2702eadb (backlog 9bd65d7c): a fresh
    /// pull at the company root by an agent signing as its ALIAS, which
    /// the server committed as the agent's registered id and resolved to
    /// the deepest queue under the root.
    fn deepest_queue_alias_routes(
        method: &str,
        path: &str,
        body: &Value,
    ) -> Option<(&'static str, String)> {
        match (method, path) {
            ("GET", "/api/stations") => Some(("200 OK", json!({"total":3,"data":[
                {"name":"algedonic","id":"algedonic-row","parent":null,"status":"active"},
                {"name":"engineering","id":"engineering-row","parent":"algedonic-row","status":"active"},
                {"name":"build","id":"build-row","parent":"engineering-row","status":"active"}
            ]}).to_string())),
            ("POST", "/api/stations/algedonic/claim-next") => Some((
                "201 Created",
                serde_json::to_string_pretty(&json!({
                    "version":2,"actor":"agent-claude","event_actor":"agent-claude",
                    "request_id":body["request_id"],
                    "station":{"name":"algedonic","id":"algedonic-row","kind":"group"},
                    "claim_station":{"name":"build","id":"build-row"},
                    "station_resolution":"deepest-queue",
                    "selected":{"job_id":PACKET,"step_id":"s-build"},
                    "claimed_step":{"id":"s-build","job_id":PACKET,"spec_slug":"build",
                        "status":"active","assignee_id":"agent-claude",
                        "metadata":{"authority_role":"platform-admin"}},
                }))
                .unwrap(),
            )),
            _ => None,
        }
    }

    /// REQUEST 2702eadb, COMMITTED AND THEN REFUSED (backlog 9bd65d7c).
    /// Measured live 2026-11-19T06:29Z on build 4bda2861: the server
    /// committed the claim and stored an original naming `agent-claude`
    /// (the registered id the agents registry ties to the CLI's
    /// `claude@algedonic.dev`) and the pulled group station, with the
    /// deepest queue under it as `claim_station`; the CLI compared the
    /// actor literally, refused its own original, and left a claimed step
    /// with no run. The pull files the run, and ends its journal.
    #[tokio::test]
    async fn an_alias_pull_resolved_to_the_deepest_queue_files_its_run() {
        let (base, log, packet, run) =
            half_open_stub(row_with_block(), deepest_queue_alias_routes).await;
        {
            // What the server's commit did to the source step.
            let mut packet = packet.lock().unwrap();
            let step = step_mut(&mut packet, "s-build").unwrap();
            step["status"] = json!("active");
            step["assignee_id"] = json!("agent-claude");
        }
        let answer = native_empty_pull_at(&base, None).await;
        assert!(
            matches!(answer, Ok(Some(_))),
            "its own original is this pull's claim: {answer:?}"
        );
        assert!(
            log.calls
                .lock()
                .unwrap()
                .iter()
                .any(|(method, path, _)| method == "POST" && path == "/api/jobs"),
            "the run is filed"
        );
        assert!(
            run.lock().unwrap().as_ref().unwrap()["metadata"]["selected_by"]["next"]
                ["receipt_json"]
                .as_str()
                .is_some_and(|original| original.contains("deepest-queue")),
            "the original is kept on the run"
        );
        assert!(
            crate::station_pull::Journal::open(&base, "claude@algedonic.dev")
                .unwrap()
                .pending_station()
                .is_none(),
            "a handed claim ends its transport journal"
        );
    }

    #[tokio::test]
    async fn a_seated_robot_can_name_only_the_root_for_its_native_pull() {
        let (base, log, _, _) = half_open_stub(row_with_block(), native_empty_pull_routes).await;
        let answer = native_empty_pull_at(&base, Some("company")).await;
        assert!(
            matches!(answer, Ok(None)),
            "the declared root is available: {answer:?}"
        );
        let calls = log.calls.lock().unwrap();
        assert!(
            calls
                .iter()
                .any(|(m, p, _)| m == "POST" && p == "/api/stations/company/claim-next")
        );
        assert!(!calls.iter().any(|(_, p, _)| p.contains("/engineering/")));
    }

    #[tokio::test]
    async fn a_native_pull_refusal_does_not_fall_through_to_the_root() {
        let (base, log, _, _) = half_open_stub(row_with_block(), |method, path, body| {
            if method == "POST" && path == "/api/stations/engineering/claim-next" {
                Some(("409 Conflict", "native owner refused this claim".into()))
            } else {
                native_empty_pull_routes(method, path, body)
            }
        })
        .await;
        let error = native_empty_pull_at(&base, None).await.unwrap_err();
        assert!(format!("{error:#}").contains("native owner refused this claim"));
        assert!(
            !log.calls
                .lock()
                .unwrap()
                .iter()
                .any(|(_, p, _)| p == "/api/stations/company/claim-next")
        );
    }

    #[tokio::test]
    async fn an_uncertain_native_pull_retries_the_original_request_identity() {
        let (base, log, _, _) = half_open_stub(row_with_block(), |method, path, body| {
            if method == "POST" && path == "/api/stations/engineering/claim-next" {
                Some((
                    "500 Internal Server Error",
                    "native commit acknowledgement uncertain".into(),
                ))
            } else {
                native_empty_pull_routes(method, path, body)
            }
        })
        .await;
        for _ in 0..2 {
            let error = native_empty_pull_at(&base, None).await.unwrap_err();
            assert!(format!("{error:#}").contains("native commit acknowledgement uncertain"));
        }
        let calls = log.calls.lock().unwrap();
        let requests: Vec<_> = calls
            .iter()
            .filter(|(m, p, _)| m == "POST" && p.ends_with("/claim-next"))
            .map(|(_, _, body)| body["request_id"].clone())
            .collect();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[0], requests[1],
            "an uncertain commit is reconciled by replaying its original request"
        );
    }

    #[tokio::test]
    async fn native_pull_refuses_generated_and_undeclared_stations_before_claiming() {
        let (base, log, _, _) = half_open_stub(row_with_block(), native_empty_pull_routes).await;
        for station in [
            "a.platform-admin.opus-5-5",
            "q.platform-admin.task",
            "undeclared",
        ] {
            let error = native_empty_pull_at(&base, Some(station))
                .await
                .unwrap_err();
            assert!(format!("{error:#}").contains(station));
        }
        assert!(
            !log.calls
                .lock()
                .unwrap()
                .iter()
                .any(|(method, _, _)| method == "POST")
        );
    }

    fn native_claimed_pull(packet: &Arc<Mutex<Value>>) -> Pulled {
        let claimed = {
            let mut packet = packet.lock().unwrap();
            let step = step_mut(&mut packet, "s-build").unwrap();
            step["job_id"] = json!(PACKET);
            step["status"] = json!("active");
            step["assignee_id"] = json!("claude@algedonic.dev");
            step.clone()
        };
        let original = serde_json::to_string_pretty(&json!({
            "version":1,"actor":"claude@algedonic.dev","request_id":uuid::Uuid::new_v4(),
            "station":{"name":"company","id":"company-row"},
            "selected":{"job_id":PACKET,"step_id":"s-build"},"claimed_step":claimed,
        }))
        .unwrap();
        Pulled {
            walk: json!({"station":"company","receipt_json":original,"run_id":RUN}),
            registered: None,
        }
    }

    async fn dispatch_native_pull(base: &str, pulled: &Pulled) -> Result<Dispatched> {
        super::dispatch_to(
            &crate::sor_client::machine_client().unwrap(),
            base,
            &repo(),
            PACKET,
            Some("build"),
            Some(pulled),
            &Overrides::default(),
            false,
            None,
            "claude@algedonic.dev",
            "emp-david",
            "boss-dev-0",
            BriefSource::Rendered,
            None,
        )
        .await
    }

    #[tokio::test]
    async fn an_uncertain_native_run_create_does_not_release_its_claim_blind() {
        let (base, _, packet, _) = half_open_stub(row_with_block(), |method, path, _| {
            (method == "POST" && path == "/api/jobs")
                .then(|| ("500 Internal Server Error", "run create reply lost".into()))
        })
        .await;
        let pulled = native_claimed_pull(&packet);
        let error = dispatch_native_pull(&base, &pulled).await.unwrap_err();
        assert!(format!("{error:#}").contains("run create reply lost"));
        let packet = packet.lock().unwrap();
        assert_eq!(
            packet["steps"][1]["status"], "active",
            "a run may have committed under the durable planned id"
        );
        assert_eq!(packet["steps"][1]["assignee_id"], "claude@algedonic.dev");
    }

    #[tokio::test]
    async fn a_replayed_native_pull_never_files_its_planned_run_twice() {
        let (base, log, packet, run) = half_open_stub(row_with_block(), |_, _, _| None).await;
        let pulled = native_claimed_pull(&packet);
        *run.lock().unwrap() = Some(json!({"id":RUN,"kind":"agent-run","status":"open",
            "metadata":{"packet":PACKET,"step":"build","agent_id":"claude@algedonic.dev"},"steps":[]}));
        let answer = dispatch_native_pull(&base, &pulled).await;
        assert!(
            answer.is_err(),
            "an existing run is reconciled rather than filed again"
        );
        assert!(
            !log.calls
                .lock()
                .unwrap()
                .iter()
                .any(|(method, path, _)| method == "POST" && path == "/api/jobs")
        );
        assert_eq!(packet.lock().unwrap()["steps"][1]["status"], "active");
    }

    /// Review 2748d351 B3: the create committed and its reply was lost (or
    /// the process died before its pins), so the run stands with its
    /// originals unpinned. The retry the uncertain create asks for finds
    /// that run, files no second one, and pins what its COMMITTED record
    /// references — each to the run, under its key — and says so.
    #[tokio::test]
    async fn a_replayed_native_pull_pins_the_originals_its_admitted_run_references() {
        let (base, log, packet, run) = half_open_stub(row_with_block(), |_, _, _| None).await;
        let pulled = native_claimed_pull(&packet);
        let http = crate::sor_client::machine_client().unwrap();
        let content = crate::attach::tests::store().await;
        let actor = "claude@algedonic.dev";
        let brief = crate::dispatch_brief::retain_text_at(
            &http,
            &content,
            actor,
            PACKET,
            &"the complete brief, too large to ride inline\n".repeat(12_000),
        )
        .await
        .unwrap();
        let snapshot =
            crate::dispatch_brief::retain_text_at(&http, &content, actor, PACKET, "the snapshot")
                .await
                .unwrap();
        let record = crate::start_inputs::RUN_KEY;
        *run.lock().unwrap() = Some(json!({"id":RUN,"kind":"agent-run","status":"open",
            "metadata":{"packet":PACKET,"step":"build","agent_id":actor,
                "brief":brief.clone(), record:{"snapshot":snapshot.clone()}},"steps":[]}));

        let answer = dispatch_to_with_content(
            &http,
            &base,
            &repo(),
            PACKET,
            Some("build"),
            Some(&pulled),
            &Overrides::default(),
            false,
            None,
            actor,
            "emp-david",
            "boss-dev-0",
            BriefSource::Rendered,
            None,
            Some(&content),
            |_| bail!("this replayed native pull has no repair car"),
        )
        .await;
        let said = format!("{:#}", answer.expect_err("an existing run is reconciled"));
        assert!(
            !log.calls
                .lock()
                .unwrap()
                .iter()
                .any(|(method, path, _)| method == "POST" && path == "/api/jobs"),
            "no second run is filed"
        );
        let rows: Vec<Value> = http
            .get(format!(
                "{content}/api/files?target_kind=job&target_id={PACKET}"
            ))
            .header("x-boss-user", crate::identity::header(actor))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        for (key, held) in [
            ("brief".to_string(), &brief),
            (format!("{record}.snapshot"), &snapshot),
        ] {
            let file = held["file_id"].as_str().unwrap();
            let row = rows
                .iter()
                .find(|r| r["id"] == json!(file))
                .unwrap_or_else(|| panic!("{key}: file {file} is not listed"));
            assert_eq!(row["pin"]["packet"], json!(RUN), "{key}: {row}");
            assert_eq!(row["pin"]["key"], json!(key), "{key}: {row}");
        }
        for want in [
            format!("planned run {RUN} already exists"),
            "2 retained original(s) pinned".to_string(),
            "nothing filed".to_string(),
        ] {
            assert!(said.contains(&want), "{want:?} missing from: {said}");
        }
    }

    #[tokio::test]
    async fn a_completed_native_run_clears_its_pending_transport_journal() {
        let saved = Arc::new(Mutex::new(json!({})));
        let read_saved = saved.clone();
        let (base, log) = serve(move |method, path, _, body| {
            let state = read_saved.lock().unwrap();
            if method == "POST" && path == "/api/stations/engineering/claim-next" {
                return (
                    "201 Created",
                    state["original"].as_str().unwrap().to_owned(),
                );
            }
            if method == "GET"
                && path == format!("/api/jobs/{}", state["run_id"].as_str().unwrap_or("unset"))
            {
                return (
                    "200 OK",
                    json!({"id":state["run_id"],"kind":"agent-run","status":"closed"}).to_string(),
                );
            }
            if method == "GET" && path == format!("/api/jobs/{PACKET}") {
                let mut source = packet_without_projection();
                source["steps"][1]["status"] = json!("completed");
                return ("200 OK", source.to_string());
            }
            native_empty_pull_routes(method, path, body)
                .unwrap_or_else(|| ("404 Not Found", format!("unstubbed {method} {path}")))
        })
        .await;
        let mut journal =
            crate::station_pull::Journal::open(&base, "claude@algedonic.dev").unwrap();
        let pending = journal.request("engineering").unwrap();
        let original = serde_json::to_string_pretty(&json!({
            "version":1,"actor":"claude@algedonic.dev","request_id":pending.request_id,
            "station":{"name":"engineering","id":"engineering-row"},
            "selected":{"job_id":PACKET,"step_id":"s-build"},
            "claimed_step":{"id":"s-build","job_id":PACKET,"spec_slug":"build","status":"active","assignee_id":"claude@algedonic.dev"},
        })).unwrap();
        journal.remember(&original).unwrap();
        *saved.lock().unwrap() = json!({"run_id":pending.run_id,"original":original});
        drop(journal);
        assert!(
            native_empty_pull_at(&base, None).await.is_err(),
            "the existing run is named before another pull"
        );
        assert!(
            crate::station_pull::Journal::open(&base, "claude@algedonic.dev")
                .unwrap()
                .pending_station()
                .is_none(),
            "a closed run and completed source retire the transport cache without touching either record"
        );
        assert!(
            !log.calls
                .lock()
                .unwrap()
                .iter()
                .any(|(method, path, _)| method == "POST" && path == "/api/jobs")
        );
    }

    #[tokio::test]
    async fn a_recorded_native_resource_refusal_ends_the_transport_attempt() {
        let (base, log, _, _) = half_open_stub(row_with_block(), |method, path, body| {
            if method == "POST" && path == "/api/stations/engineering/claim-next" {
                use sha2::Digest;
                let consumed = json!({"version":1});
                let digest = hex::encode(sha2::Sha256::digest(
                    boss_core::job::canonical_json_bytes(&consumed),
                ));
                Some(("409 Conflict",serde_json::to_string_pretty(&json!({
                    "version":2,"actor":"claude@algedonic.dev","request_id":body["request_id"],
                    "station":{"name":"engineering","id":"engineering-row"},
                    "selected":{"job_id":PACKET,"step_id":"s-build"},"outcome":"resource-refused",
                    "refused_step":{"id":"s-build","job_id":PACKET,"status":"ready"},
                    "refusal":{"pool":"fixture-pool","reason":"capacity_exhausted"},
                    "owner_consumption":consumed,"owner_consumption_hash":digest,
                })).unwrap()))
            } else {
                native_empty_pull_routes(method, path, body)
            }
        })
        .await;
        let error = native_empty_pull_at(&base, None).await.unwrap_err();
        assert!(format!("{error:#}").contains("resource-refused"));
        assert!(
            crate::station_pull::Journal::open(&base, "claude@algedonic.dev")
                .unwrap()
                .pending_station()
                .is_none(),
            "a proven refusal made no claim, so it must not replay forever after capacity returns"
        );
        assert!(
            !log.calls
                .lock()
                .unwrap()
                .iter()
                .any(|(_, path, _)| path == "/api/stations/company/claim-next"),
            "the refusal still stops this pull instead of routing around it"
        );
    }

    /// THE PULL DECLINES A PACKET A CAR ALREADY CARRIES, AND ASKS AGAIN
    /// (backlog 96d3dd84). Measured 2026-11-27: `boss dispatch --next` was
    /// handed item 78576624 at least five times running, each refused
    /// ALREADY A CAR (car f2331744, held for review), and each pull ended
    /// there, so the seat pulled nothing. Here the station's head is a
    /// packet an open car names as its item: the door refuses it in its
    /// own words, the claim is handed back, and the SAME pull asks the
    /// station again with that packet declined — then the root, with it
    /// still declined — rather than ending. No run is filed.
    #[tokio::test]
    async fn a_pull_declines_a_packet_a_car_carries_and_asks_the_station_again() {
        const CARRYING: &str = "f2331744-0000-4000-8000-000000000001";
        let packet = Arc::new(Mutex::new(packet_without_projection()));
        let kept = packet.clone();
        let car = json!({
            "id": CARRYING, "kind": "ship-a-change", "status": "open",
            "metadata": { boss_jobs::car::BACKLOG_ITEM: PACKET, "branch": "fix/the-carried-slice" },
        });
        let (base, log) = serve(move |method, path, target, body| {
            let step = format!("/api/jobs/{PACKET}/steps/s-build");
            let declined = body["declined"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id == PACKET));
            match (method, path) {
                ("POST", "/api/stations/engineering/claim-next") if !declined => {
                    let mut source = kept.lock().unwrap();
                    let claimed = step_mut(&mut source, "s-build").unwrap();
                    claimed["job_id"] = json!(PACKET);
                    claimed["status"] = json!("active");
                    claimed["assignee_id"] = json!("claude@algedonic.dev");
                    let original = json!({
                        "version":1,"actor":"claude@algedonic.dev","request_id":body["request_id"],
                        "station":{"name":"engineering","id":"engineering-row"},
                        "selected":{"job_id":PACKET,"step_id":"s-build"},"claimed_step":claimed.clone(),
                    });
                    ("201 Created", serde_json::to_string_pretty(&original).unwrap())
                }
                ("POST", "/api/stations/engineering/claim-next") => {
                    ("204 No Content", String::new())
                }
                ("GET", p) if p == format!("/api/jobs/{PACKET}") => {
                    ("200 OK", kept.lock().unwrap().to_string())
                }
                ("GET", p) if p == format!("/api/jobs/{CARRYING}") => ("200 OK", car.to_string()),
                ("GET", "/api/jobs") if target.contains("kind=ship-a-change") => (
                    "200 OK",
                    json!({ "data": [car.clone()], "total": 1 }).to_string(),
                ),
                ("PATCH", p) if p == format!("{step}/metadata") => {
                    let mut source = kept.lock().unwrap();
                    merge_into(&mut step_mut(&mut source, "s-build").unwrap()["metadata"], body);
                    ("204 No Content", String::new())
                }
                ("PUT", p) if p == step => {
                    put_into(step_mut(&mut kept.lock().unwrap(), "s-build").unwrap(), body);
                    ("204 No Content", String::new())
                }
                _ => native_empty_pull_routes(method, path, body)
                    .unwrap_or_else(|| ("404 Not Found", format!("unstubbed {method} {target}"))),
            }
        })
        .await;

        let answer = native_empty_pull_at(&base, None).await;
        assert!(
            matches!(answer, Ok(None)),
            "a declined head is passed over, and the queues behind it are empty: {answer:?}"
        );
        let calls = log.calls.lock().unwrap().clone();
        let pulls: Vec<_> = calls
            .iter()
            .filter(|(m, p, _)| m == "POST" && p.ends_with("/claim-next"))
            .collect();
        assert_eq!(
            pulls
                .iter()
                .map(|(_, p, b)| (p.as_str(), b.get("declined").cloned()))
                .collect::<Vec<_>>(),
            vec![
                ("/api/stations/engineering/claim-next", None),
                (
                    "/api/stations/engineering/claim-next",
                    Some(json!([PACKET]))
                ),
                ("/api/stations/company/claim-next", Some(json!([PACKET]))),
            ],
            "the first ask is the request every caller sent; then the station, then the root, \
             each with the carried packet declined"
        );
        assert_ne!(
            pulls[0].2["request_id"], pulls[1].2["request_id"],
            "the attempt the door refused has ended, so the next ask is a fresh request"
        );
        let source = packet.lock().unwrap().clone();
        let build = &source["steps"][1];
        assert_eq!(
            build["status"], "ready",
            "the claim is handed back: {build}"
        );
        assert!(build["assignee_id"].is_null(), "{build}");
        assert!(
            !calls
                .iter()
                .any(|(method, path, _)| method == "POST" && path == "/api/jobs"),
            "no run is filed for a packet a car carries"
        );
        assert!(
            crate::station_pull::Journal::open(&base, "claude@algedonic.dev")
                .unwrap()
                .pending_station()
                .is_none(),
            "every attempt of the pull ended"
        );
    }

    #[tokio::test]
    async fn a_workflow_refusal_after_native_claim_leaves_the_next_pull_independent() {
        use boss_core::job::StepStatus;
        use boss_jobs::agent_spec::{projected, resolved};
        use boss_jobs::registry::{StepSpec, WorkflowSpec};

        const BUILD: &str = "39d0b528-ff69-4cb8-ba82-408b641da66d";
        let mut packet = packet_without_projection();
        let build = step_mut(&mut packet, "s-build").unwrap();
        build["id"] = json!(BUILD);
        build["job_id"] = json!(PACKET);
        let source = Arc::new(Mutex::new(packet));
        let served = source.clone();
        let receipts = Arc::new(Mutex::new(Vec::<Value>::new()));
        let committed = receipts.clone();
        let active = Mutex::new(WorkflowSpec::platform_seed(
            "backlog-item",
            "Test backlog",
            "test",
            vec!["custom".into()],
            vec![StepSpec {
                title: "build".into(),
                kind: "task".into(),
                agent: Some(
                    serde_json::from_value(row_with_block()["steps"][1]["agent"].clone()).unwrap(),
                ),
                ..Default::default()
            }],
        ));
        let (base, log) = serve(move |method, path, target, body| {
            if method == "POST" && path == "/api/stations/engineering/claim-next" {
                let mut receipts = committed.lock().unwrap();
                if let Some(original) = receipts
                    .iter()
                    .find(|receipt| receipt["request_id"] == body["request_id"])
                {
                    return ("201 Created", original.to_string());
                }
                let mut packet = served.lock().unwrap();
                let step = step_mut(&mut packet, BUILD).unwrap();
                let current: boss_core::job::Step = serde_json::from_value(step.clone()).unwrap();
                let mut active = active.lock().unwrap();
                let qualified = resolved(&current, Some(&active));
                if current.status != StepStatus::Ready
                    || current.assignee_id.is_some()
                    || projected(&qualified.metadata).is_none()
                {
                    return ("204 No Content", String::new());
                }
                step["status"] = json!("active");
                step["assignee_id"] = json!("agent-claude");
                let original = json!({
                    "version": 1,
                    "actor": "agent-claude",
                    "request_id": body["request_id"],
                    "station": {"name": "engineering", "id": "engineering-row"},
                    "selected": {"job_id": PACKET, "step_id": BUILD},
                    "claimed_step": step
                });
                let answer = original.to_string();
                receipts.push(original);
                // The legacy step resolved on selection. Dispatch reads
                // the next active workflow row, after the block was removed.
                active.version += 1;
                active.steps[0].agent = None;
                return ("201 Created", answer);
            }
            if method == "GET" && path == format!("/api/jobs/{PACKET}") {
                return ("200 OK", served.lock().unwrap().to_string());
            }
            if path == format!("/api/jobs/{PACKET}/steps/{BUILD}/metadata") && method == "PATCH" {
                merge_into(&mut served.lock().unwrap()["steps"][1]["metadata"], body);
                return ("204 No Content", String::new());
            }
            if path == format!("/api/jobs/{PACKET}/steps/{BUILD}") && method == "PUT" {
                put_into(&mut served.lock().unwrap()["steps"][1], body);
                return ("204 No Content", String::new());
            }
            match (method, path) {
                ("GET", "/api/jobs/assignments") => no_urgent_work(),
                ("GET", "/api/jobs") => ("200 OK", json!({"total": 0, "data": []}).to_string()),
                ("GET", "/api/workflows/backlog-item") => {
                    ("200 OK", json!(*active.lock().unwrap()).to_string())
                }
                _ => native_empty_pull_routes(method, path, body)
                    .unwrap_or_else(|| ("404 Not Found", format!("unstubbed {method} {target}"))),
            }
        })
        .await;

        let error = native_empty_pull_at(&base, Some("engineering"))
            .await
            .unwrap_err();
        let said = format!("{error:#}");
        assert!(said.contains("declares no agent block"), "{said}");
        assert!(said.contains("is RELEASED"), "{said}");
        let released = source.lock().unwrap()["steps"][1].clone();
        assert_eq!(released["status"], "ready");
        assert!(released["assignee_id"].is_null());

        assert!(
            native_empty_pull_at(&base, Some("engineering"))
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(receipts.lock().unwrap().len(), 1, "only one native claim");
        assert_eq!(source.lock().unwrap()["steps"][1], released);
        let calls = log.calls.lock().unwrap();
        let requests: Vec<_> = calls
            .iter()
            .filter(|(method, path, _)| {
                method == "POST" && path == "/api/stations/engineering/claim-next"
            })
            .map(|(_, _, body)| &body["request_id"])
            .collect();
        assert_eq!(requests.len(), 2);
        assert_ne!(
            requests[0], requests[1],
            "a later pull must use a new request"
        );
        assert!(
            !calls
                .iter()
                .any(|(method, path, _)| method == "POST" && path == "/api/jobs")
        );
    }

    /// The journal as request ca07ee84 left it (backlog 614c2bb7): a
    /// pending pull at a station, with no receipt, from an earlier run.
    fn journaled_request(base: &str) -> uuid::Uuid {
        crate::station_pull::Journal::open(base, "claude@algedonic.dev")
            .unwrap()
            .request("engineering")
            .unwrap()
            .request_id
    }

    /// The deadline refusal ca07ee84 met, answered by claim-next.
    fn deadline_refusal(method: &str, path: &str) -> Option<(&'static str, String)> {
        (method == "POST" && path == "/api/stations/engineering/claim-next").then(|| {
            (
                "409 Conflict",
                "station selection refused: selection ingress deadline expired before commit dispatch"
                    .into(),
            )
        })
    }

    /// The request id a receipt-door read names.
    fn door_request(method: &str, path: &str) -> Option<String> {
        (method == "GET")
            .then(|| path.strip_prefix("/api/stations/claims/"))
            .flatten()
            .map(str::to_owned)
    }

    /// REQUEST ca07ee84, REPLAYED FOR TWO DAYS (backlog 614c2bb7). After an
    /// answered refusal the pull asks the receipt door; its own 404 says
    /// the store holds nothing for the request, so the journal ends it and
    /// the next pull opens a fresh one. Measured live 2026-11-18T18:31Z:
    /// the same id from 2026-11-17 was sent again.
    #[tokio::test]
    async fn a_refusal_the_receipt_door_holds_nothing_for_ends_the_journaled_request() {
        let (base, log, _, _) = half_open_stub(row_with_block(), |method, path, body| {
            deadline_refusal(method, path)
                .or_else(|| {
                    door_request(method, path).map(|id| {
                        (
                            "404 Not Found",
                            json!({"request_id": id, "receipt": null}).to_string(),
                        )
                    })
                })
                .or_else(|| native_empty_pull_routes(method, path, body))
        })
        .await;
        let stale = journaled_request(&base);
        let error = native_empty_pull_at(&base, None).await.unwrap_err();
        let said = format!("{error:#}");
        assert!(said.contains("before commit dispatch"), "{said}");
        assert!(said.contains(&stale.to_string()), "{said}");
        assert!(said.contains("fresh request"), "{said}");
        let calls = log.calls.lock().unwrap().clone();
        assert!(
            calls.iter().any(|(method, path, body)| method == "POST"
                && path == "/api/stations/engineering/claim-next"
                && body["request_id"] == stale.to_string()),
            "the journaled request is sent once more, so the server can answer for it"
        );
        assert!(
            calls.iter().any(|(method, path, _)| method == "GET"
                && *path == format!("/api/stations/claims/{stale}")),
            "the receipt door is asked about that request"
        );
        let mut journal =
            crate::station_pull::Journal::open(&base, "claude@algedonic.dev").unwrap();
        assert!(
            journal.pending_station().is_none(),
            "a request the store holds nothing for is ended, not replayed"
        );
        assert_ne!(
            journal.request("engineering").unwrap().request_id,
            stale,
            "the next pull opens a fresh request"
        );
    }

    /// The protection kept: a door that cannot be read in its own words —
    /// here a bare 404, a server without the door — says nothing about a
    /// claim that may have committed, so the journal keeps the request.
    #[tokio::test]
    async fn a_refusal_the_receipt_door_cannot_answer_keeps_the_journaled_request() {
        let (base, _, _, _) = half_open_stub(row_with_block(), |method, path, body| {
            deadline_refusal(method, path)
                .or_else(|| door_request(method, path).map(|_| ("404 Not Found", String::new())))
                .or_else(|| native_empty_pull_routes(method, path, body))
        })
        .await;
        let stale = journaled_request(&base);
        let said = format!("{:#}", native_empty_pull_at(&base, None).await.unwrap_err());
        assert!(said.contains("pending request kept"), "{said}");
        let mut journal =
            crate::station_pull::Journal::open(&base, "claude@algedonic.dev").unwrap();
        assert_eq!(journal.pending_station(), Some("engineering"));
        assert_eq!(journal.request("engineering").unwrap().request_id, stale);
    }

    /// Review a5cd0260 [P2]: a 404 naming the request but never stating
    /// `"receipt": null` is an error body, not an absence. serde_json reads
    /// a missing member as Null, so only an explicitly present null may end
    /// the journal; this one must keep the same pending request.
    #[tokio::test]
    async fn a_review_404_without_an_explicit_absence_marker_keeps_the_journal() {
        let (base, _, _, _) = half_open_stub(row_with_block(), |method, path, body| {
            deadline_refusal(method, path)
                .or_else(|| {
                    door_request(method, path).map(|id| {
                        (
                            "404 Not Found",
                            json!({"request_id": id, "error": "receipt route unavailable"})
                                .to_string(),
                        )
                    })
                })
                .or_else(|| native_empty_pull_routes(method, path, body))
        })
        .await;
        let stale = journaled_request(&base);
        let said = format!("{:#}", native_empty_pull_at(&base, None).await.unwrap_err());
        assert!(said.contains("pending request kept"), "{said}");
        let mut journal =
            crate::station_pull::Journal::open(&base, "claude@algedonic.dev").unwrap();
        assert_eq!(journal.pending_station(), Some("engineering"));
        assert_eq!(journal.request("engineering").unwrap().request_id, stale);
    }

    /// A door that holds an original for the request keeps it too: that
    /// claim committed, and the next pull replays it.
    #[tokio::test]
    async fn a_refusal_whose_request_holds_a_receipt_keeps_the_journaled_request() {
        let (base, _, _, _) = half_open_stub(row_with_block(), |method, path, body| {
            deadline_refusal(method, path)
                .or_else(|| {
                    door_request(method, path).map(|id| {
                        (
                            "200 OK",
                            serde_json::to_string_pretty(&json!({
                                "version":1,"actor":"claude@algedonic.dev","request_id":id,
                                "station":{"name":"engineering","id":"engineering-row"},
                                "selected":{"job_id":PACKET,"step_id":"s-build"},
                                "claimed_step":{"id":"s-build","job_id":PACKET,"spec_slug":"build","status":"active","assignee_id":"claude@algedonic.dev"},
                            }))
                            .unwrap(),
                        )
                    })
                })
                .or_else(|| native_empty_pull_routes(method, path, body))
        })
        .await;
        let stale = journaled_request(&base);
        let said = format!("{:#}", native_empty_pull_at(&base, None).await.unwrap_err());
        assert!(said.contains("replays it"), "{said}");
        let mut journal =
            crate::station_pull::Journal::open(&base, "claude@algedonic.dev").unwrap();
        assert_eq!(journal.request("engineering").unwrap().request_id, stale);
    }

    #[tokio::test]
    async fn an_incomplete_urgent_queue_refuses_before_claim_or_filing() {
        // A cut own queue, and a whole one from a server that does not
        // echo held=own (older than backlog fa402f71): both refuse.
        let cut: Fault = |m, p, _| {
            (m == "GET" && p == "/api/jobs/assignments").then(|| ("200 OK", json!({"for": {"ids": ["agent-claude"], "roles": [], "held": "own"}, "data": [], "total": 1007, "truncated": true}).to_string()))
        };
        let old: Fault = |m, p, _| {
            (m == "GET" && p == "/api/jobs/assignments").then(|| ("200 OK", json!({"for": {"ids": ["agent-claude"], "roles": ["platform-admin"]}, "data": [], "total": 0, "truncated": false}).to_string()))
        };
        for fault in [cut, old] {
            let (base, log, _, run) = half_open_stub(row_with_block(), fault).await;
            let err = dispatch_rendered(&base)
                .await
                .expect_err("incomplete judgment refuses");
            assert!(format!("{err:#}").contains("urgent-first"), "{err:#}");
            assert!(
                !log.calls
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(m, p, _)| m == "POST" && p.ends_with("/claim"))
            );
            assert!(run.lock().unwrap().is_none());
        }
    }

    pub(crate) fn row_with_block() -> Value {
        json!({
            "kind": "backlog-item",
            "version": 7,
            "steps": [
                { "title": "triage", "kind": "task" },
                { "title": "build", "kind": "task",
                  "agent": { "profile": "builder", "model": "opus-5[1m]", "budget_usd": 5, "effort": "high" } },
            ],
        })
    }

    /// A landed car at TWO open steps, in the order the forge files them:
    /// `proven` first, then `landed-review` — the shape landed review
    /// 06b3f635 met on cost car b58e8c36 (backlog 4661a4a6). Each step
    /// carries its own title, fields, procedure and projected block, so a
    /// brief that names one and prints the other is visible in every
    /// section a reader works from.
    fn a_landed_car_at_proven_and_landed_review() -> Value {
        json!({
            "id": PACKET,
            "kind": boss_jobs::regions::CAR_KIND,
            "title": "Cost source car",
            "status": "open",
            "priority": "standard",
            "opened_on": "2026-10-11",
            "metadata": { "merged": "true" },
            "steps": [
                { "id": "s-review", "spec_slug": "review", "status": "completed", "metadata": {} },
                { "id": "s-proven", "spec_slug": "proven", "kind": "task", "status": "ready",
                  "title": "Proven in prod",
                  "fields": [
                      { "name": "verified", "field_type": "string", "required": true, "filled_by": "executor" },
                      { "name": "proof", "field_type": "string", "required": true, "filled_by": "executor" },
                  ],
                  "metadata": {
                      "authority_role": "platform-admin",
                      "procedure": "PROVEN-PROCEDURE: observe the change working in PRODUCTION.",
                      "agent_profile": "analyst", "agent_model": "opus-5-5",
                      "agent_budget_usd": 2.0, "agent_effort": "medium",
                  } },
                { "id": "s-landed-review", "spec_slug": "landed-review", "kind": "task", "status": "ready",
                  "title": "Reviewed after landing",
                  "fields": [
                      { "name": "verdict", "field_type": "clean|findings", "required": true, "filled_by": "executor" },
                      { "name": "findings", "field_type": "string", "required": true, "filled_by": "executor" },
                      { "name": "reviewed", "field_type": "string", "required": true, "filled_by": "executor" },
                  ],
                  "metadata": {
                      "authority_role": "platform-admin",
                      "procedure": "LANDED-REVIEW-PROCEDURE: an independent review of a change that LANDED.",
                      "agent_profile": "reviewer", "agent_model": "opus-5-5",
                      "agent_budget_usd": 3.0, "agent_effort": "medium",
                  } },
            ],
        })
    }

    /// THE BRIEF PRINTS THE STEP THE DISPATCH SELECTED (backlog
    /// 4661a4a6, measured by landed review 06b3f635, 2026-10-11).
    /// `boss dispatch <car> --step landed-review` claimed exactly
    /// `landed-review` and filed the run with `step=landed-review`, and
    /// the START it printed carried THE STEP "Proven in prod" with
    /// `proof` and `verified` required — because the renderer re-derived
    /// the step as the FIRST open one, which was `proven`. The reviewer
    /// was handed one step's contract and a claim on another. Every half
    /// of the brief that names a step — the position line, the
    /// specification, its fields and procedure, and the rules' profile —
    /// is now the step the claim names.
    #[tokio::test]
    async fn an_explicit_step_is_the_step_the_brief_prints() {
        let (base, log) = stub(a_landed_car_at_proven_and_landed_review(), json!({}), false).await;
        let prompt = dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            Some("landed-review"),
            None,
            &Overrides::default(),
            false,
            "claude@algedonic.dev",
            "emp-david",
            "boss-dev-0",
            BriefSource::Rendered,
        )
        .await
        .expect("dispatches")
        .prompt;

        let calls = log.calls.lock().unwrap().clone();
        let claims: Vec<String> = calls
            .iter()
            .filter(|(m, p, _)| m == "POST" && p.contains("/claim"))
            .map(|(_, p, _)| p.split('?').next().unwrap().to_string())
            .collect();
        assert_eq!(
            claims,
            vec![format!("/api/jobs/{PACKET}/steps/s-landed-review/claim")],
            "the claim is the selected step's"
        );
        let filed = calls
            .iter()
            .find(|(m, p, _)| m == "POST" && p == "/api/jobs")
            .map(|(_, _, b)| b.clone())
            .expect("the run is filed");
        assert_eq!(filed["metadata"]["step"], "landed-review");
        assert_eq!(filed["metadata"]["profile"], "reviewer");

        // The position line.
        assert!(
            prompt.contains(
                "now at: Reviewed after landing\n        step `landed-review`, kind task"
            ),
            "the position is the selected step: {prompt}"
        );
        // The specification: title, slug, kind, fields, procedure.
        assert!(
            prompt.contains(
                "== THE STEP — its own specification, verbatim from the step ==\n\n\
                 Reviewed after landing — step `landed-review`, kind task"
            ),
            "THE STEP is the selected step: {prompt}"
        );
        for field in [
            "verdict   clean|findings   REQUIRED",
            "findings   string   REQUIRED",
            "reviewed   string   REQUIRED",
        ] {
            assert!(prompt.contains(field), "carries {field}: {prompt}");
        }
        assert!(prompt.contains("LANDED-REVIEW-PROCEDURE"), "{prompt}");
        // The rules are the selected step's profile's.
        assert!(
            prompt.contains("== THE RULES — profile `reviewer`"),
            "the rules are the reviewer's: {prompt}"
        );
        // And nothing of the earlier open step's contract.
        for other in [
            "Proven in prod",
            "step `proven`",
            "PROVEN-PROCEDURE",
            "proof   string",
            "verified   string",
        ] {
            assert!(
                !prompt.contains(other),
                "the earlier ready step leaks into the brief ({other}): {prompt}"
            );
        }
    }

    /// The control: a selector naming no step of the packet is refused
    /// BEFORE the claim — nothing claimed, nothing filed — and is never
    /// answered by briefing whichever step is open first.
    #[tokio::test]
    async fn an_unknown_step_selector_is_refused_before_anything_is_claimed() {
        let (base, log) = stub(a_landed_car_at_proven_and_landed_review(), json!({}), false).await;
        let err = dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            Some("landed-reveiw"),
            None,
            &Overrides::default(),
            false,
            "claude@algedonic.dev",
            "emp-david",
            "boss-dev-0",
            BriefSource::Rendered,
        )
        .await
        .expect_err("refused");
        let text = format!("{err:#}");
        assert!(text.contains("has no step `landed-reveiw`"), "{text}");
        assert_eq!(writes_of(&log), 0, "nothing claimed, nothing filed");
    }

    #[tokio::test]
    async fn a_hook_cannot_claim_a_non_opus_model_for_an_opus_definition() {
        let (base, log) = stub(packet_without_projection(), row_with_block(), false).await;
        let result = dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            None,
            None,
            &Overrides {
                model: Some("gpt-6.1-sol".into()),
                ..Overrides::default()
            },
            false,
            "claude@algedonic.dev",
            "emp-david",
            "h",
            BriefSource::Handed {
                prompt: "p",
                session: None,
            },
        )
        .await;
        assert!(
            result.is_err(),
            "an opus definition cannot execute a GPT declaration"
        );
        assert_eq!(
            writes_of(&log),
            0,
            "incompatible controls refuse before claim"
        );
    }

    #[tokio::test]
    async fn named_recovery_dispatch_never_falls_back_to_an_ordinary_claim() {
        let (base, log) = stub(packet_without_projection(), row_with_block(), false).await;
        let result = dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            None,
            None,
            &Overrides {
                resume_recovery: true,
                ..Overrides::default()
            },
            false,
            "claude@algedonic.dev",
            "emp-david",
            "boss-dev-0",
            BriefSource::Rendered,
        )
        .await;
        assert!(result.is_err(), "the stub only knows the ordinary route");
        let calls = log.calls.lock().unwrap();
        let writes: Vec<_> = calls
            .iter()
            .filter(|(method, _, _)| matches!(method.as_str(), "POST" | "PATCH" | "PUT"))
            .map(|(method, path, _)| (method.as_str(), path.as_str()))
            .collect();
        let expected = format!("/api/jobs/{PACKET}/steps/s-build/claim/resume-recovery");
        assert_eq!(writes, [("POST", expected.as_str())]);
    }

    /// The whole sequence: read, resolve the block off the row, claim,
    /// file, read back, print, complete `briefed` — and the prompt is
    /// the brief plus the run section, byte for byte what the packet
    /// records.
    #[tokio::test]
    async fn a_dispatch_claims_files_prints_and_briefs() {
        let (base, log) = stub(packet_without_projection(), row_with_block(), false).await;
        let over = Overrides {
            budget_usd: Some(3.0),
            ..Overrides::default()
        };
        let prompt = dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            None,
            None,
            &over,
            false,
            "claude@algedonic.dev",
            "emp-david",
            "boss-dev-0",
            BriefSource::Rendered,
        )
        .await
        .expect("dispatches")
        .prompt;

        let calls = log.calls.lock().unwrap().clone();
        let seq: Vec<(String, String)> = calls
            .iter()
            .map(|(m, p, _)| (m.clone(), p.split('?').next().unwrap().to_string()))
            .collect();
        assert_eq!(
            seq,
            vec![
                ("GET".to_string(), format!("/api/jobs/{PACKET}")),
                // The landed-work read (a7837d81), BEFORE the claim:
                // a packet a merged car already names is refused while
                // nothing has been claimed and nothing filed.
                ("GET".to_string(), "/api/jobs".to_string()),
                // …and, with no closing car in flight, the item's open
                // partial cars, one of which may be owed a repair
                // (390f9e55).
                ("GET".to_string(), "/api/jobs".to_string()),
                // The urgent-first read (90bff1f3), BEFORE the claim:
                // the caller's own queue, one read for a standard step.
                ("GET".to_string(), "/api/jobs/assignments".to_string()),
                // What is already named (17bcc877): partial, closing and
                // also-answer cars are all read while nothing is held.
                ("GET".to_string(), "/api/jobs".to_string()),
                ("GET".to_string(), "/api/jobs".to_string()),
                ("GET".to_string(), "/api/jobs".to_string()),
                ("GET".to_string(), "/api/workflows/backlog-item".to_string()),
                (
                    "POST".to_string(),
                    format!("/api/jobs/{PACKET}/steps/s-build/claim")
                ),
                // THE BRIEF IS RENDERED FROM A RE-READ, AFTER THE
                // CLAIM (c8faa7f3): the claim door moves the step to
                // `active`, and the brief used to be rendered before
                // it, so every dispatched agent read `status ready`
                // about a step it already held.
                ("GET".to_string(), format!("/api/jobs/{PACKET}")),
                ("POST".to_string(), "/api/jobs".to_string()),
                (
                    "PATCH".to_string(),
                    format!("/api/jobs/{PACKET}/steps/s-build/metadata")
                ),
                ("GET".to_string(), format!("/api/jobs/{RUN}")),
                // Who the run's Building belongs to (2f7b8c00): the
                // registry is asked for the dispatching login's
                // registered id while Building is still pending, placed
                // with it, and read back — nothing else places it since
                // the matchmaker retired (review fb32661d).
                ("GET".to_string(), "/api/agents".to_string()),
                (
                    "PUT".to_string(),
                    format!("/api/jobs/{RUN}/steps/run-building")
                ),
                ("GET".to_string(), format!("/api/jobs/{RUN}")),
                // `briefed` completes as TWO writes (e39a9d2a): its
                // field through the merge door, then the status alone.
                (
                    "PATCH".to_string(),
                    format!("/api/jobs/{RUN}/steps/run-briefed/metadata")
                ),
                // …read back before the status is sent (e381689d): a
                // 204 from the merge door is a claim, the step is the
                // fact.
                ("GET".to_string(), format!("/api/jobs/{RUN}")),
                (
                    "PUT".to_string(),
                    format!("/api/jobs/{RUN}/steps/run-briefed")
                ),
                // The placed Building's claim reads the run first
                // (587f395a); this run declares no worker receipt, so
                // nothing is claimed for it.
                ("GET".to_string(), format!("/api/jobs/{RUN}")),
            ],
            "the claim precedes the filing, the edge follows the run that exists, \
             and the brief precedes the completion"
        );

        // THE EDGE (dd6d44b7): the claimed step says which run is
        // executing it, so nothing downstream has to infer it — the
        // crew board's BUILDING lane, and the rule that delivers an
        // analyst run when this step completes. Found by WHAT it is
        // rather than by index, for the same reason the filing below
        // is: the landed-work read (a7837d81) shifted every position.
        let edge = &calls
            .iter()
            .find(|(m, p, _)| m == "PATCH" && p.ends_with("/steps/s-build/metadata"))
            .expect("the claimed step names the run executing it")
            .2;
        assert_eq!(
            *edge,
            json!({ "agent_run": RUN }),
            "a merging PATCH naming the run, and nothing else"
        );

        // The filing, found by WHAT it is rather than by where it sits
        // in the sequence: the index moved when the landed-work read
        // was added in front of the claim (a7837d81), and a positional
        // read of a call log re-breaks on every such addition.
        let filed = &calls
            .iter()
            .find(|(m, p, _)| m == "POST" && p == "/api/jobs")
            .expect("the run is filed")
            .2;
        assert_eq!(filed["kind"], "agent-run");
        assert_eq!(filed["metadata"]["packet"], PACKET);
        assert_eq!(filed["metadata"]["step"], "build");
        assert_eq!(filed["metadata"]["agent"], "claude@algedonic.dev");
        assert_eq!(
            filed["metadata"]["model"], "opus-5[1m]",
            "from the row's block"
        );
        assert_eq!(
            filed["metadata"]["budget_usd"], 3.0,
            "the override, and only it"
        );
        assert_eq!(filed["metadata"]["effort"], "high");
        assert!(
            filed["metadata"].get("worktree").is_none(),
            "the dispatcher's cwd is not the run's worktree (a3355e14)"
        );
        assert_eq!(filed["metadata"]["host"], "boss-dev-0");
        let brief = filed["metadata"]["brief"].as_str().unwrap();
        assert!(
            prompt.starts_with(brief),
            "the prompt IS the recorded brief, then the run"
        );
        assert!(
            brief.contains("Decided as proposed, after car 1."),
            "the packet, verbatim"
        );
        assert!(brief.contains("== THE INVARIANTS"));
        assert!(brief.contains("# Builder rules"), "the profile's document");
        assert!(prompt.contains(&format!("export BOSS_AGENT_RUN={RUN}")));

        let merged = &calls
            .iter()
            .find(|(m, p, _)| m == "PATCH" && p.ends_with("/steps/run-briefed/metadata"))
            .expect("the briefed field goes through the merge door")
            .2;
        assert_eq!(
            *merged,
            json!({ "prompt_bytes": prompt.len().to_string() }),
            "only the field travels; the step's stored keys stay where they are"
        );
        let briefed = &calls
            .iter()
            .find(|(m, p, _)| m == "PUT" && p.ends_with("/steps/run-briefed"))
            .expect("the briefed step is completed")
            .2;
        assert_eq!(*briefed, json!({ "status": "completed" }));
    }

    #[tokio::test]
    async fn accumulated_evidence_dispatch_keeps_the_event_bounded_and_the_prompt_whole() {
        let (base, log) = stub(packet_without_projection(), row_with_block(), false).await;
        // Nested JSON evidence expands when copied into a JSON string, as
        // the actual2710 packet's retained observation does (c495addb).
        let brief = "{\"observation\":\"full original evidence\"}\n".repeat(30_000);
        let content = crate::attach::tests::store().await;
        let actor = boss_testing::test_values::example_email();
        let dispatched = dispatch_to_with_content(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            None,
            None,
            &Overrides::default(),
            false,
            None,
            &actor,
            "emp-david",
            "boss-dev-0",
            BriefSource::Handed {
                prompt: &brief,
                session: None,
            },
            None,
            Some(&content),
            crate::review_verdict::forge_sha,
        )
        .await
        .unwrap();
        assert!(
            dispatched.prompt.starts_with(&brief),
            "full prompt must not be clipped"
        );
        let body = log
            .calls
            .lock()
            .unwrap()
            .iter()
            .find(|(m, p, _)| m == "POST" && p == "/api/jobs")
            .unwrap()
            .2
            .clone();
        assert!(
            serde_json::to_vec(&body).unwrap().len() < boss_events::outbox::MAX_STAGED_EVENT_BYTES,
            "accumulated evidence makes the run creation event undispatchable"
        );
        assert_eq!(
            crate::dispatch_brief::read_at(
                &crate::sor_client::machine_client().unwrap(),
                &content,
                &actor,
                &body["metadata"]["brief"]
            )
            .await
            .unwrap(),
            brief
        );
    }

    /// A TRUST-BOUNDARY ITEM IS DISPATCHED HELD (backlog 486dde37). The
    /// operator marked about ten cars by hand on 2026-09-27, each by
    /// remembering to tell the builder; the mark now rides the item and
    /// the prompt the builder is handed names the hold and the exact
    /// `--hold` its gate must carry — and the run packet records the
    /// brief that said so.
    #[tokio::test]
    async fn a_trust_boundary_items_dispatch_tells_the_builder_to_gate_held() {
        let mut packet = packet_without_projection();
        packet["metadata"]["trust_boundary"] =
            json!({ "area": "credentials", "reason": "reads the broker's Secret" });
        let (base, log) = stub(packet, row_with_block(), false).await;
        let prompt = dispatch_to(&base).await.expect("dispatches").prompt;
        assert!(prompt.contains("== TRUST BOUNDARY —"), "{prompt}");
        assert!(prompt.contains("reads the broker's Secret"), "{prompt}");
        assert!(
            prompt.contains(&format!(
                "--hold 'trust-boundary car (area credentials, item {})",
                &PACKET[..8]
            )),
            "the exact flag, beside the park flags: {prompt}"
        );
        let filed = log
            .calls
            .lock()
            .unwrap()
            .iter()
            .find(|(m, p, _)| m == "POST" && p == "/api/jobs")
            .expect("the run is filed")
            .2
            .clone();
        assert!(
            filed["metadata"]["brief"]
                .as_str()
                .unwrap()
                .contains("== TRUST BOUNDARY —"),
            "the record of what the builder was told carries it"
        );

        // And an unmarked item's prompt carries no such section.
        let (base, _) = stub(packet_without_projection(), row_with_block(), false).await;
        let plain = dispatch_to(&base).await.expect("dispatches").prompt;
        assert!(!plain.contains("== TRUST BOUNDARY —"), "{plain}");
    }

    fn briefed_calls(log: &Log) -> Vec<String> {
        log.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, p, _)| p.contains("/steps/run-briefed"))
            .map(|(m, _, _)| m.clone())
            .collect()
    }

    async fn dispatch_to(base: &str) -> Result<Dispatched> {
        dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            base,
            &repo(),
            PACKET,
            None,
            None,
            &Overrides::default(),
            false,
            "claude@algedonic.dev",
            "emp-david",
            "boss-dev-0",
            BriefSource::Rendered,
        )
        .await
    }

    // ---- URGENT FIRST (backlog 90bff1f3) ------------------------------

    const URGENT: &str = "c1d16aa6-5a1e-4c3b-9d2e-0000000000a1";

    /// An urgent backlog-item, open, its build READY and nominated to the
    /// dispatching actor's registry id — the shape of the five builds of
    /// 2026-10-19/20, as agent-claude's own `for=me` answer showed seven
    /// such rows on 2026-10-20 (status ready, assignee its id, no run).
    fn urgent_packet(metadata: Value) -> Value {
        json!({
            "id": URGENT, "kind": "backlog-item", "title": "An urgent build nobody started",
            "status": "open", "priority": "urgent", "opened_on": "2026-10-19",
            "metadata": metadata,
            "steps": [
                { "id": "u-triage", "spec_slug": "triage", "status": "completed",
                  "completed_at": "2026-10-20T09:00:00Z", "metadata": {} },
                { "id": "u-build", "spec_slug": "build", "status": "ready",
                  "assignee_id": "agent-claude",
                  "metadata": { "authority_role": "platform-admin" } },
            ],
        })
    }

    /// The caller's own queue as `assignments?for=me&held=own` answers
    /// it: rows, the ids it was read for, no role, and the echo the
    /// urgent-first door requires (backlog fa402f71).
    fn queue_of(rows: Vec<Value>) -> Value {
        let n = rows.len();
        json!({
            "data": rows, "total": n,
            "for": { "ids": ["claude@algedonic.dev", "agent-claude"], "roles": [], "held": "own" },
        })
    }

    fn urgent_row(status: &str) -> Value {
        json!({ "job_id": URGENT, "job_title": "An urgent build nobody started",
                "workflow": "backlog-item", "priority": "urgent", "opened_on": "2026-10-19",
                "step": { "id": "u-build", "spec_slug": "build", "status": status,
                          "assignee_id": "agent-claude", "metadata": {} } })
    }

    /// A jobs API serving a whole RENDERED dispatch of PACKET (standard)
    /// and the urgent-first door's reads: the caller's queue, the urgent
    /// packet, the open runs and cars that name it, and a station `s`
    /// holding PACKET for `--next`.
    async fn urgent_stub(
        queue: Value,
        urgent: Value,
        runs: Vec<Value>,
        cars: Vec<Value>,
    ) -> (String, Log) {
        urgent_stub_at(
            packet_without_projection(),
            vec![],
            queue,
            urgent,
            runs,
            cars,
        )
        .await
    }

    /// [`urgent_stub`] with PACKET served as `target`, and each of
    /// `others` served at its own id — a car and its item.
    async fn urgent_stub_at(
        target: Value,
        others: Vec<Value>,
        queue: Value,
        urgent: Value,
        runs: Vec<Value>,
        cars: Vec<Value>,
    ) -> (String, Log) {
        urgent_stub_yard(target, others, queue, urgent, runs, cars, None).await
    }

    /// [`urgent_stub_at`] serving `yard` at `/api/yard/status` — the read
    /// an owed review's rank takes (backlog 544984e5); `None` leaves it
    /// unstubbed, as every other fixture here has it.
    async fn urgent_stub_yard(
        target: Value,
        others: Vec<Value>,
        queue: Value,
        urgent: Value,
        runs: Vec<Value>,
        cars: Vec<Value>,
        yard: Option<Value>,
    ) -> (String, Log) {
        let run: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        let page = |rows: &Vec<Value>| json!({ "data": rows, "total": rows.len() }).to_string();
        let (runs, cars) = (page(&runs), page(&cars));
        let other = move |p: &str| {
            others
                .iter()
                .find(|o| p == format!("/api/jobs/{}", o["id"].as_str().unwrap_or("?")))
                .map(Value::to_string)
        };
        serve(move |method, path, target_path, body| match (method, path) {
            ("GET", p) if p == format!("/api/jobs/{PACKET}") => ("200 OK", target.to_string()),
            ("GET", p) if p == format!("/api/jobs/{URGENT}") => ("200 OK", urgent.to_string()),
            ("GET", p) if other(p).is_some() => ("200 OK", other(p).unwrap_or_default()),
            ("GET", "/api/jobs/assignments") => ("200 OK", queue.to_string()),
            ("GET", "/api/yard/status") if yard.is_some() => {
                ("200 OK", yard.as_ref().map(Value::to_string).unwrap_or_default())
            }
            ("GET", "/api/tenant/edit-level") => {
                ("200 OK", json!({ "edit_level": null }).to_string())
            }
            ("GET", "/api/jobs") if target_path.contains("kind=agent-run") => {
                ("200 OK", runs.clone())
            }
            ("GET", "/api/jobs") if target_path.contains("kind=ship-a-change") => {
                ("200 OK", cars.clone())
            }
            ("GET", "/api/jobs") => ("200 OK", json!({ "data": [], "total": 0 }).to_string()),
            ("GET", "/api/workflows/backlog-item") => ("200 OK", row_with_block().to_string()),
            ("GET", "/api/stations/s/queue") => (
                "200 OK",
                json!({ "data": [{ "id": PACKET }], "total": 1 }).to_string(),
            ),
            // `s` is a tree station under a root (design 6e42c6de): the
            // one `--next --station s` may name.
            ("GET", "/api/stations") => (
                "200 OK",
                json!({ "total": 2, "data": [
                    { "name": "r", "id": "r-0000", "parent": null },
                    { "name": "s", "id": "s-0000", "parent": "r-0000" },
                ] })
                .to_string(),
            ),
            ("GET", "/api/agents") => (
                "200 OK",
                json!({ "total": 1, "data": [
                    { "id": "agent-claude", "default_model": "opus-5[1m]",
                      "aliases": ["claude@algedonic.dev"], "stations": [] },
                ] })
                .to_string(),
            ),
            ("POST", p) if p.ends_with("/claim") => (
                "200 OK",
                json!({ "status": "active", "assignee_id": "claude@algedonic.dev" }).to_string(),
            ),
            ("POST", "/api/jobs") => {
                let mut filed = body.clone();
                filed["id"] = json!(RUN);
                filed["steps"] = json!([
                    { "id": "run-claimed", "spec_slug": "claimed", "status": "completed", "metadata": {} },
                    { "id": "run-briefed", "spec_slug": "briefed", "status": "ready",
                      "metadata": { "authority_role": "platform-admin" } },
                    { "id": "run-building", "spec_slug": "building", "status": "pending", "metadata": {} },
                ]);
                *run.lock().unwrap() = Some(filed);
                ("201 Created", json!({ "id": RUN }).to_string())
            }
            ("GET", p) if p == format!("/api/jobs/{RUN}") => match run.lock().unwrap().clone() {
                Some(r) => ("200 OK", r.to_string()),
                None => ("404 Not Found", "no such job".into()),
            },
            ("PUT", p) if p.starts_with(&format!("/api/jobs/{RUN}/steps/")) => {
                kept_placement(&run, RUN, method, p, body).unwrap_or_else(|| run_step_put(body))
            }
            ("PATCH", p) if p.starts_with(&format!("/api/jobs/{RUN}/steps/")) => {
                stub_merge(&run, RUN, p, body);
                ("204 No Content", String::new())
            }
            ("PATCH", p) if p.starts_with(&format!("/api/jobs/{PACKET}/")) => {
                ("204 No Content", String::new())
            }
            _ => ("404 Not Found", format!("unstubbed {method} {target_path}")),
        })
        .await
    }

    /// `boss dispatch PACKET` with `--force-standard --why <why>`.
    async fn dispatch_forced(base: &str, why: &str) -> Result<Dispatched> {
        super::dispatch_to(
            &crate::sor_client::machine_client().unwrap(),
            base,
            &repo(),
            PACKET,
            None,
            None,
            &Overrides::default(),
            false,
            Some(why),
            "claude@algedonic.dev",
            "emp-david",
            "boss-dev-0",
            BriefSource::Rendered,
            None,
        )
        .await
    }

    fn wrote(log: &Log) -> Vec<(String, String)> {
        log.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _, _)| m != "GET")
            .map(|(m, p, _)| (m.clone(), p.clone()))
            .collect()
    }

    /// THE DEFECT, REFUSED (backlog 90bff1f3). Measured 2026-10-19/20:
    /// agent-claude-b dispatched ~32 standard builds while five urgent
    /// builds assigned to it sat READY with no run. A standard dispatch
    /// by an actor holding one is refused before anything is claimed or
    /// filed, naming the urgent step, the command that starts it, and
    /// the escape.
    #[tokio::test]
    async fn a_standard_dispatch_is_refused_while_your_urgent_build_is_ready() {
        let (base, log) = urgent_stub(
            queue_of(vec![urgent_row("ready")]),
            urgent_packet(json!({})),
            vec![],
            vec![],
        )
        .await;
        let err = dispatch_to(&base).await.expect_err("refused");
        let why = format!("{err:#}");
        assert!(why.contains("URGENT FIRST"), "{why}");
        assert!(why.contains(&URGENT[..8]), "names the urgent step: {why}");
        assert!(
            why.contains(&format!("boss dispatch {} --step build", &URGENT[..8])),
            "the command for the first: {why}"
        );
        assert!(
            why.contains(&format!(
                "boss dispatch {} --step build --force-standard --why '",
                &PACKET[..8]
            )),
            "the escape: {why}"
        );
        assert_eq!(wrote(&log), Vec::new(), "nothing claimed, filed or written");
    }

    /// AND FROM THE QUEUE: `--next` taking a standard step nobody holds
    /// while the caller's urgent build waits is refused the same way —
    /// the urgent step need not be in that station at all.
    #[tokio::test]
    async fn a_native_selected_standard_step_is_refused_while_urgent_work_waits() {
        let (base, log, packet, _) = half_open_stub(row_with_block(), |method, path, _| {
            if method == "GET" && path == "/api/jobs/assignments" {
                Some(("200 OK", queue_of(vec![urgent_row("ready")]).to_string()))
            } else if method == "GET" && path == format!("/api/jobs/{URGENT}") {
                Some(("200 OK", urgent_packet(json!({})).to_string()))
            } else {
                None
            }
        })
        .await;
        let pulled = native_claimed_pull(&packet);
        let err = dispatch_native_pull(&base, &pulled)
            .await
            .expect_err("refused");
        let why = format!("{err:#}");
        assert!(
            why.contains(&format!("boss dispatch {} --step build", &URGENT[..8])),
            "{why}"
        );
        assert!(
            !log.calls.lock().unwrap().iter().any(|(method, path, _)| {
                method == "POST" && (path == "/api/jobs" || path.ends_with("/claim"))
            }),
            "no run filed and no second source claim"
        );
        assert_eq!(
            packet.lock().unwrap()["steps"][1]["status"],
            "ready",
            "the unfiled native hold is released"
        );
    }

    #[tokio::test]
    async fn an_unread_urgent_queue_reports_the_actual_claim_handback() {
        let (base, log, packet, run) = half_open_stub(row_with_block(), |method, path, _| {
            (method == "GET" && path == "/api/jobs/assignments")
                .then(|| ("503 Service Unavailable", "urgent queue unavailable".into()))
        })
        .await;

        let named = dispatch_to(&base)
            .await
            .expect_err("the urgent read failed");
        let named = format!("{named:#}");
        assert!(named.contains("urgent queue unavailable"), "{named}");
        assert!(named.contains("nothing claimed, nothing filed"), "{named}");
        assert!(wrote(&log).is_empty());

        let pulled = native_claimed_pull(&packet);
        let native = dispatch_native_pull(&base, &pulled)
            .await
            .expect_err("the same urgent read failed after the native claim");
        let native = format!("{native:#}");
        assert_eq!(packet.lock().unwrap()["steps"][1]["status"], "ready");
        assert!(run.lock().unwrap().is_none());
        assert!(native.contains("urgent queue unavailable"), "{native}");
        assert!(native.contains("the claim is handed back"), "{native}");
        assert!(!native.contains("nothing claimed"), "{native}");
    }

    #[tokio::test]
    async fn a_native_refusal_names_the_retained_run_edge_for_reconciliation() {
        let (base, log, packet, _) = half_open_stub(row_with_block(), |method, path, _| {
            if method == "GET" && path == "/api/jobs/assignments" {
                Some(("200 OK", queue_of(vec![urgent_row("ready")]).to_string()))
            } else if method == "GET" && path == format!("/api/jobs/{URGENT}") {
                Some(("200 OK", urgent_packet(json!({})).to_string()))
            } else {
                None
            }
        })
        .await;
        let recorded = "11dec1ae-5710-48dd-b33e-cb11631ebcb6";
        packet.lock().unwrap()["steps"][1]["metadata"][boss_jobs::agent_runs::EDGE_KEY] =
            json!(recorded);
        let pulled = native_claimed_pull(&packet);

        let error = dispatch_native_pull(&base, &pulled)
            .await
            .expect_err("the urgent-first door refuses after the native claim");
        let refusal = format!("{error:#}");
        let step = &packet.lock().unwrap()["steps"][1];
        assert_eq!(step["status"], "active");
        assert_eq!(step["metadata"][boss_jobs::agent_runs::EDGE_KEY], recorded);
        assert_eq!(
            wrote(&log),
            [],
            "the existing hold and run edge stay intact"
        );
        assert!(refusal.contains("URGENT FIRST"), "{refusal}");
        assert!(refusal.contains("read the recorded run first"), "{refusal}");
        assert!(
            refusal.contains(&format!("boss job get {recorded}")),
            "{refusal}"
        );
        assert!(
            refusal.contains("verify that you hold the current step"),
            "{refusal}"
        );
        assert!(
            refusal.contains("any run it names is finished or dead"),
            "{refusal}"
        );
        assert!(
            refusal.contains(&format!("boss step release {PACKET} --step build")),
            "{refusal}"
        );
    }

    #[tokio::test]
    async fn a_native_refusal_with_an_unconfirmed_run_names_the_holder_and_safe_read() {
        let claim = HeldClaim {
            packet: PACKET.to_owned(),
            step_id: String::new(),
            slug: "build".to_owned(),
            holder: Some("agent-claude".to_owned()),
            recorded_run: None,
            release: false,
        };
        let fail_on_request = |_, _, _| async {
            panic!("a retained claim diagnostic must not make a request");
        };
        let error = hand_back_unfiled_claim(
            &fail_on_request,
            &claim,
            "claude@algedonic.dev",
            anyhow::anyhow!("fixture refusal"),
        )
        .await;
        let refusal = format!("{error:#}");
        assert!(
            refusal.contains("recorded holder: agent-claude"),
            "{refusal}"
        );
        assert!(
            refusal.contains(&format!("boss job get {PACKET}")),
            "{refusal}"
        );
        assert!(refusal.contains("boss job get <run-id>"), "{refusal}");
        assert!(
            refusal.contains("verify that you hold the current step"),
            "{refusal}"
        );
        assert!(
            refusal.contains("any run it names is finished or dead"),
            "{refusal}"
        );
        assert!(
            refusal.contains(&format!("boss step release {PACKET} --step build")),
            "{refusal}"
        );
    }

    /// THE ESCAPE IS ON THE RECORD. `--force-standard --why` admits the
    /// dispatch, and the why is written to the standard packet's
    /// `dispatch_note` BEFORE the claim, and rides the run.
    #[tokio::test]
    async fn force_standard_admits_and_puts_the_why_on_the_packet_and_the_run() {
        let (base, log) = urgent_stub(
            queue_of(vec![urgent_row("ready")]),
            urgent_packet(json!({})),
            vec![],
            vec![],
        )
        .await;
        let why = "the deploy window for this fix closes at 17:00Z";
        dispatch_forced(&base, why).await.expect("admitted");
        let calls = log.calls.lock().unwrap().clone();
        let at = |want: &dyn Fn(&(String, String, Value)) -> bool| {
            calls.iter().position(want).expect("the call was made")
        };
        let noted = at(&|(m, p, _)| m == "PATCH" && *p == format!("/api/jobs/{PACKET}/metadata"));
        let claimed = at(&|(m, p, _)| m == "POST" && p.ends_with("/claim"));
        assert!(noted < claimed, "the why is recorded before the claim");
        let note = &calls[noted].2[crate::urgent_first::NOTE_KEY];
        assert_eq!(note["kind"], crate::urgent_first::NOTE_KIND);
        assert_eq!(note["why"], why);
        assert_eq!(note["by"], "claude@algedonic.dev");
        assert_eq!(note["step"], "build");
        assert_eq!(note["overrode"][0]["packet"], URGENT);
        let filed = &calls[at(&|(m, p, _)| m == "POST" && p == "/api/jobs")].2;
        assert_eq!(
            filed["metadata"][crate::urgent_first::RUN_KEY],
            *note,
            "the run carries the same record"
        );
    }

    /// A REFUSED DISPATCH LEAVES NO NOTE (review e22dd1c6). The note was
    /// written at the urgent-first door, before the block read, the venue
    /// door and the launch plan, so a dispatch one of them refused left a
    /// `dispatch_note` for an override that never took effect. Here the
    /// packet's kind has no Workflow row to read a block from.
    #[tokio::test]
    async fn a_forced_dispatch_a_later_door_refuses_leaves_no_note() {
        let mut target = packet_without_projection();
        target["kind"] = json!("a-kind-with-no-row");
        let (base, log) = urgent_stub_at(
            target,
            vec![],
            queue_of(vec![urgent_row("ready")]),
            urgent_packet(json!({})),
            vec![],
            vec![],
        )
        .await;
        dispatch_forced(&base, "the deploy window closes at 17:00Z")
            .await
            .expect_err("no agent block: refused");
        assert_eq!(wrote(&log), Vec::new(), "no note, no claim, no run");
    }

    /// AS TODAY when nothing urgent is the caller's to start: an urgent
    /// step already ACTIVE (being worked), and an empty queue.
    #[tokio::test]
    async fn with_no_ready_urgent_step_the_dispatch_is_admitted_as_today() {
        for queue in [queue_of(vec![urgent_row("active")]), queue_of(vec![])] {
            let (base, log) = urgent_stub(queue, urgent_packet(json!({})), vec![], vec![]).await;
            dispatch_to(&base).await.expect("admitted");
            assert!(
                !wrote(&log)
                    .iter()
                    .any(|(_, p)| *p == format!("/api/jobs/{PACKET}/metadata")),
                "no note without an override"
            );
        }
    }

    /// WHAT IS NOT STARTABLE DOES NOT REFUSE: an urgent step an open
    /// agent-run already names, a packet waiting on a design (the
    /// `waiting_on` edge a design-review rides), and an item a car parked
    /// HELD at the dock carries.
    #[tokio::test]
    async fn urgent_work_a_run_a_design_or_a_held_car_holds_does_not_refuse() {
        let run = json!({ "id": RUN, "kind": "agent-run", "status": "open",
                          "metadata": { "packet": URGENT, "step": "build" } });
        // Parked HELD: at its review step, ready, carrying the `hold`
        // `boss gate --hold` writes — the shape `orient::dock_hold` reads.
        let car = json!({ "id": "e7f3ed8c-0000-4000-8000-0000000000ca", "kind": "ship-a-change",
                          "status": "open",
                          "steps": [{ "id": "c-review", "spec_slug": "review", "title": "Open for review",
                                      "status": "ready",
                                      "metadata": { "hold": "trust-boundary car: waits for its review" } }],
                          "metadata": { "backlog_item": URGENT, "branch": "fix/the-urgent-build" } });
        let design = json!({ "waiting_on": "9f1d0c2a-0000-4000-8000-00000000d351" });
        for (said, packet, runs, cars) in [
            ("an open run", urgent_packet(json!({})), vec![run], vec![]),
            ("a design", urgent_packet(design), vec![], vec![]),
            ("a held car", urgent_packet(json!({})), vec![], vec![car]),
        ] {
            let (base, log) =
                urgent_stub(queue_of(vec![urgent_row("ready")]), packet, runs, cars).await;
            dispatch_to(&base)
                .await
                .unwrap_or_else(|e| panic!("{said}: admitted, got {e:#}"));
            // What urgent-first passed is on the run, not only on stderr
            // (backlog 3eb1d84d).
            let calls = log.calls.lock().unwrap();
            let (_, _, filed) = calls
                .iter()
                .find(|(m, p, _)| m == "POST" && p == "/api/jobs")
                .expect("the run is filed");
            let passed = &filed["metadata"][crate::urgent_first::PASSED_KEY];
            assert_eq!(passed["count"], 1, "{said}: {passed}");
            assert!(
                passed["passed"][0]
                    .as_str()
                    .is_some_and(|p| p.starts_with(&URGENT[..8])),
                "{said}: {passed}"
            );
        }
    }

    /// The urgent item a car carries — not URGENT, whose build is the
    /// caller's other ready urgent step.
    const URGENT_ITEM: &str = "90bff1f3-134e-4cb5-a5fd-0000000000b2";

    fn urgent_item() -> Value {
        let mut item = urgent_packet(json!({}));
        item["id"] = json!(URGENT_ITEM);
        item
    }

    /// A car of `item` at its review step, READY for the caller and HELD
    /// for that review, filed `standard` as every car is (boss-jobs
    /// car.rs) — the shape of car 97f72427 at its review, 2026-10-20.
    fn held_car(id: &str, item: &str) -> Value {
        json!({
            "id": id, "kind": boss_jobs::regions::CAR_KIND,
            "title": "The urgent item's car", "status": "open", "priority": "standard",
            "opened_on": "2026-10-20",
            "metadata": { "backlog_item": item, "branch": "fix/the-urgent-item" },
            "steps": [{ "id": "c-review", "spec_slug": "review", "kind": "task",
                        "title": "Open for review", "status": "ready",
                        "assignee_id": "agent-claude",
                        "metadata": { "hold": "trust-boundary car: waits for its review",
                                      "authority_role": "platform-admin",
                                      "agent_profile": "reviewer", "agent_model": "opus-5-5",
                                      "agent_budget_usd": 3.0, "agent_effort": "medium" } }],
        })
    }

    /// F1 OF REVIEW e22dd1c6, THE REVIEWER'S SCENARIO. The door read
    /// urgency off the dispatched packet's own priority, and every car is
    /// filed standard, so an actor holding a ready urgent build was
    /// REFUSED the review of an urgent item's held car — the one dispatch
    /// a trust-boundary hold on urgent work waits for — unless it wrote a
    /// note calling that review standard. A car ranks as its item: the
    /// review is urgent work, admitted, and no note is written.
    #[tokio::test]
    async fn the_review_of_an_urgent_items_car_is_urgent_work_and_admitted() {
        let (base, log) = urgent_stub_at(
            held_car(PACKET, URGENT_ITEM),
            vec![urgent_item()],
            queue_of(vec![urgent_row("ready")]),
            urgent_packet(json!({})),
            vec![],
            vec![],
        )
        .await;
        dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            Some("review"),
            None,
            &Overrides::default(),
            false,
            "claude@algedonic.dev",
            "emp-david",
            "boss-dev-0",
            BriefSource::Rendered,
        )
        .await
        .unwrap_or_else(|e| panic!("the urgent item's review is admitted, got {e:#}"));
        assert!(
            !wrote(&log)
                .iter()
                .any(|(_, p)| *p == format!("/api/jobs/{PACKET}/metadata")),
            "no dispatch_note: nothing was overridden"
        );
    }

    /// F1, the other half: that held review is urgent work the caller
    /// could start, so a STANDARD dispatch while it waits is refused the
    /// same way, naming the car's review.
    #[tokio::test]
    async fn a_ready_held_review_of_an_urgent_items_car_refuses_standard_work() {
        let car = "e7f3ed8c-0000-4000-8000-0000000000cb";
        let row = json!({ "job_id": car, "job_title": "The urgent item's car",
                          "workflow": boss_jobs::regions::CAR_KIND, "priority": "standard",
                          "opened_on": "2026-10-20",
                          "step": { "id": "c-review", "spec_slug": "review", "status": "ready",
                                    "assignee_id": "agent-claude", "metadata": {} } });
        let (base, log) = urgent_stub_at(
            packet_without_projection(),
            vec![held_car(car, URGENT_ITEM), urgent_item()],
            queue_of(vec![row]),
            urgent_packet(json!({})),
            vec![],
            vec![],
        )
        .await;
        let err = dispatch_to(&base).await.expect_err("refused");
        let why = format!("{err:#}");
        assert!(why.contains("URGENT FIRST"), "{why}");
        assert!(
            why.contains(&format!("boss dispatch {} --step review", &car[..8])),
            "names the car's review: {why}"
        );
        assert_eq!(wrote(&log), Vec::new(), "nothing claimed, filed or written");
    }

    /// The yard as `/api/yard/status` serves a caller who reads every
    /// packet: `held` cars on an operator's hold, and the delivery
    /// policy's held-review bound.
    fn yard_holding(held: usize, bound: u64) -> Value {
        let cars: Vec<Value> = (0..held)
            .map(|i| json!({ "id": format!("held-{i}"), "kind": "operator" }))
            .collect();
        json!({ "dock_source": "station", "read_scope": "all", "held_cars": cars,
                "policy": { "stall_hours": 6, "max_red_trains": 2, "held_review_bound": bound } })
    }

    /// The review of a STANDARD item's held car, dispatched by an actor
    /// with an urgent build ready, against a yard holding `held` cars at a
    /// bound of ten.
    async fn dispatch_standard_review(held: usize) -> (Result<Dispatched>, Log) {
        dispatch_standard_review_over(yard_holding(held, 10)).await
    }

    /// [`dispatch_standard_review`] over the yard body given.
    async fn dispatch_standard_review_over(yard: Value) -> (Result<Dispatched>, Log) {
        let mut item = urgent_item();
        item["priority"] = json!("standard");
        let (base, log) = urgent_stub_yard(
            held_car(PACKET, URGENT_ITEM),
            vec![item],
            queue_of(vec![urgent_row("ready")]),
            urgent_packet(json!({})),
            vec![],
            vec![],
            Some(yard),
        )
        .await;
        let got = dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            Some("review"),
            None,
            &Overrides::default(),
            false,
            "claude@algedonic.dev",
            "emp-david",
            "boss-dev-0",
            BriefSource::Rendered,
        )
        .await;
        (got, log)
    }

    /// AN OWED REVIEW OUTRANKS AN URGENT BUILD PAST THE HELD BOUND
    /// (backlog 544984e5; design 3f6b579f D1 rule 2). Measured 2026-11-25:
    /// held cars rose from 25 to 30 while every re-review Codex tried was
    /// refused URGENT FIRST, its items being standard. At or over the
    /// delivery policy's bound the review is urgent work: admitted with no
    /// --force-standard, and no dispatch_note, since nothing was overridden.
    #[tokio::test]
    async fn a_review_owed_at_the_held_bound_is_admitted_past_a_ready_urgent_build() {
        let (got, log) = dispatch_standard_review(10).await;
        got.unwrap_or_else(|e| panic!("the owed review is admitted, got {e:#}"));
        assert!(
            !wrote(&log)
                .iter()
                .any(|(_, p)| *p == format!("/api/jobs/{PACKET}/metadata")),
            "no dispatch_note: nothing was overridden"
        );
    }

    /// …and under the bound it is the standard work it was: refused for
    /// the ready urgent build, nothing claimed.
    #[tokio::test]
    async fn under_the_held_bound_a_standard_review_still_waits_for_urgent_work() {
        let (got, log) = dispatch_standard_review(9).await;
        let why = format!("{:#}", got.expect_err("refused"));
        assert!(why.contains("URGENT FIRST"), "{why}");
        assert_eq!(wrote(&log), Vec::new(), "nothing claimed, filed or written");
    }

    /// A SCOPED SLICE AT THE BOUND LIFTS NOTHING (review ab677408 of car
    /// 7b37efdf). The same ten held cars, served as the caller's scoped
    /// slice of the dock: the pile is unread, so the review keeps its
    /// standard rank and is refused for the ready urgent build exactly as
    /// before this car — never admitted off a count of a slice.
    #[tokio::test]
    async fn a_scoped_yard_read_at_the_held_bound_does_not_lift_the_review() {
        let mut slice = yard_holding(10, 10);
        slice["read_scope"] = json!("scoped");
        let (got, log) = dispatch_standard_review_over(slice).await;
        let why = format!("{:#}", got.expect_err("refused"));
        assert!(why.contains("URGENT FIRST"), "{why}");
        assert_eq!(wrote(&log), Vec::new(), "nothing claimed, filed or written");
    }

    #[tokio::test]
    async fn your_own_held_car_does_not_refuse_a_standard_dispatch() {
        let car = "e7f3ed8c-0000-4000-8000-0000000000cb";
        let builder = "b011de00-0000-4000-8000-000000000001";
        let row = json!({"job_id":car, "workflow":boss_jobs::regions::CAR_KIND,
            "priority":"standard", "step":{"id":"c-review", "spec_slug":"review",
                "status":"ready", "assignee_id":"agent-claude"}});
        let mut own = held_car(car, URGENT_ITEM);
        own["metadata"]["agent_run"] = json!(builder);
        let (base, log) = urgent_stub_at(
            packet_without_projection(),
            vec![
                own,
                urgent_item(),
                json!({"id":builder,"kind":"agent-run",
                "status":"closed", "metadata":{"agent":"agent-claude"}}),
            ],
            queue_of(vec![row]),
            urgent_packet(json!({})),
            vec![],
            vec![],
        )
        .await;
        dispatch_to(&base)
            .await
            .expect("the builder cannot review its own car");
        assert!(
            !wrote(&log)
                .iter()
                .any(|(_, p)| *p == format!("/api/jobs/{PACKET}/metadata"))
        );
    }

    /// Run 6b6fe011, 2026-09-25 (backlog e381689d): the merge answered
    /// 204 and the key was not on the step. A merge lost once is a race,
    /// so it is written again, read back, and only then is the status
    /// sent.
    #[tokio::test]
    async fn a_briefed_field_lost_once_is_written_again_before_the_completion() {
        let (base, log) = stub_losing(
            packet_without_projection(),
            row_with_block(),
            false,
            Some(None),
            1,
            0,
        )
        .await;
        dispatch_to(&base)
            .await
            .expect("dispatches on the second write");
        assert_eq!(
            briefed_calls(&log),
            vec!["PATCH", "PATCH", "PUT"],
            "the field twice, then the status — never the status over a missing field"
        );
    }

    /// Reproduced live on run 9aa88562 at 11:26:01Z the same day: the
    /// dispatcher writes the new run's `briefed` step twice within ~25 ms
    /// of it going ready, and the completing PUT lands in that window.
    /// The jobs API now refuses the loser of that race with a named 409
    /// rather than letting it erase the other write; the status-only
    /// completion carries nothing that can be stale, so it is sent once
    /// more on exactly that refusal and on no other.
    #[tokio::test]
    async fn a_completion_that_loses_the_race_is_sent_once_more() {
        let (base, log) = stub_losing(
            packet_without_projection(),
            row_with_block(),
            false,
            Some(None),
            0,
            1,
        )
        .await;
        dispatch_to(&base)
            .await
            .expect("dispatches on the second completion");
        assert_eq!(briefed_calls(&log), vec!["PATCH", "PUT", "PUT"]);
    }

    /// Run ea76e79f, 2026-10-10 ~17:2xZ (backlog deba68e8): the
    /// completion lost the race TWICE — one retry was not enough — and
    /// the run stayed at briefed=ready with its prompt already printed,
    /// so the reviewer's `--started` was refused. The completion is
    /// idempotent (same status, same prompt_bytes), so it is re-read and
    /// sent again up to [`BRIEFED_COMPLETE_ATTEMPTS`] times.
    #[tokio::test]
    async fn a_completion_that_loses_the_race_twice_still_completes() {
        let (base, log) = stub_losing(
            packet_without_projection(),
            row_with_block(),
            false,
            Some(None),
            0,
            2,
        )
        .await;
        dispatch_to(&base)
            .await
            .expect("dispatches on the third completion");
        assert_eq!(briefed_calls(&log), vec!["PATCH", "PUT", "PUT", "PUT"]);
    }

    /// Losing every bounded attempt is not a race any longer, and it is
    /// not retried into silence: the refusal is the API's own, named.
    /// Since the prompt is printed LAST (backlog 587f395a), a printed
    /// dispatch refused here has printed nothing, so the run is one no
    /// executor could start and the verb ends it — no finishing command
    /// is owed, and none is printed.
    #[tokio::test]
    async fn a_completion_that_keeps_losing_is_refused_with_the_apis_reason() {
        let (base, log) = stub_losing(
            packet_without_projection(),
            row_with_block(),
            false,
            Some(None),
            0,
            BRIEFED_COMPLETE_ATTEMPTS,
        )
        .await;
        let err = match dispatch_to(&base).await {
            Ok(_) => panic!("a completion refused every time must not dispatch"),
            Err(e) => format!("{e:#}"),
        };
        let mut want = vec!["PATCH"];
        want.extend(std::iter::repeat_n("PUT", BRIEFED_COMPLETE_ATTEMPTS));
        assert_eq!(briefed_calls(&log), want);
        assert!(
            err.contains("completing the run's briefed step")
                && err.contains("the stub lost a step race"),
            "{err}"
        );
        assert!(
            err.contains("did not complete, so no executor could start the run"),
            "{err}"
        );
        assert!(
            !err.contains("--step briefed --field prompt_bytes"),
            "a run nobody was handed is ended, not finished by hand: {err}"
        );
    }

    /// A race the re-read shows was WON by someone completing `briefed`
    /// (a coordinator finishing it by hand, as on ea76e79f) is the
    /// outcome dispatch wanted: no further completion is sent over it.
    #[tokio::test]
    async fn a_race_lost_to_a_completed_briefed_stops_retrying() {
        let (base, log) = stub_racing(
            packet_without_projection(),
            row_with_block(),
            false,
            Some(None),
            0,
            BRIEFED_COMPLETE_ATTEMPTS,
            true,
        )
        .await;
        dispatch_to(&base)
            .await
            .expect("a briefed someone else completed is done");
        assert_eq!(briefed_calls(&log), vec!["PATCH", "PUT"]);
    }

    /// A merge that never holds is not retried into silence: the run is
    /// refused by name and `briefed` is left OPEN (no completing PUT is
    /// sent). The prompt is printed last (backlog 587f395a), so nothing
    /// was printed: the run is one no executor holds, the verb ends it,
    /// and no finishing writes are owed (f843a0c9).
    #[tokio::test]
    async fn a_briefed_field_that_never_holds_is_refused_by_name_and_left_open() {
        let (base, log) = stub_losing(
            packet_without_projection(),
            row_with_block(),
            false,
            Some(None),
            BRIEFED_ATTEMPTS,
            0,
        )
        .await;
        let err = match dispatch_to(&base).await {
            Ok(_) => panic!("a field the step does not hold must not dispatch"),
            Err(e) => format!("{e:#}"),
        };
        assert_eq!(
            briefed_calls(&log),
            vec!["PATCH"; BRIEFED_ATTEMPTS],
            "no completion over a record the step does not hold"
        );
        assert!(err.contains(&RUN[..8]), "names the run: {err}");
        assert!(
            err.contains("does not hold prompt_bytes"),
            "names the field: {err}"
        );
        assert!(
            err.contains("prompt_bytes: wrote a value but the packet has no such key"),
            "carries what the step holds instead: {err}"
        );
        assert!(
            !err.contains("To finish this run"),
            "a run nobody holds is ended, not finished by hand: {err}"
        );
        assert!(err.contains("no executor could start the run"), "{err}");
    }

    /// A step nobody declared a block for is refused BEFORE the claim —
    /// nothing is claimed, nothing is filed — and the refusal names the
    /// fix.
    #[tokio::test]
    async fn a_step_with_no_block_is_refused_before_anything_is_claimed() {
        let row_without = json!({
            "kind": "backlog-item",
            "steps": [{ "title": "build", "kind": "task" }],
        });
        let (base, log) = stub(packet_without_projection(), row_without, false).await;
        let err = dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            None,
            None,
            &Overrides::default(),
            false,
            "claude@algedonic.dev",
            "emp-david",
            "h",
            BriefSource::Rendered,
        )
        .await
        .expect_err("refused");
        let text = format!("{err:#}");
        assert!(text.contains("declares no agent block"), "{text}");
        assert!(text.contains("agent = {"), "{text}");
        let writes = log
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _, _)| m != "GET")
            .count();
        assert_eq!(writes, 0, "nothing claimed, nothing filed");
    }

    /// THE SAME REFUSAL, in a checkout whose reader HOLDS the kind: the
    /// dispatch itself asks the tree before it words the fix, so the
    /// refusal a caller reads names the hold and no publish. The wording
    /// was tested alone while a call site that handed it `Open` passed
    /// everything (review 6ff3210e, N4).
    #[tokio::test]
    async fn a_step_with_no_block_on_a_held_kind_is_refused_without_naming_the_publish() {
        if std::process::Command::new("python3")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipping: needs python3");
            return;
        }
        let checkout = boss_testing::scratch_dir("dispatch-refusal-held-kind");
        std::fs::create_dir_all(checkout.join("infra/gcp")).unwrap();
        boss_testing::write_file(
            &checkout.join("infra/gcp/workflow-holds.py"),
            "print('held\\tbacklog-item\\tdeclared in a file\\tturns on a refusal\\tbacklog 6c9183de')\n",
        );
        // The row the refusal names, as this tree carries it (f4696e6c).
        std::fs::create_dir_all(checkout.join("infra/platform/workflows")).unwrap();
        boss_testing::write_file(
            &checkout.join("infra/platform/workflows/backlog-item.toml"),
            "kind = \"backlog-item\"\n",
        );
        let row_without = json!({
            "kind": "backlog-item",
            "steps": [{ "title": "build", "kind": "task" }],
        });
        let (base, _log) = stub(packet_without_projection(), row_without, false).await;
        let err = dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &checkout,
            PACKET,
            None,
            None,
            &Overrides::default(),
            false,
            "claude@algedonic.dev",
            "emp-david",
            "h",
            BriefSource::Rendered,
        )
        .await
        .expect_err("refused");
        let text = format!("{err:#}");
        assert!(text.contains("declares no agent block"), "{text}");
        assert!(
            text.contains("HELD") && text.contains("turns on a refusal"),
            "the refusal says the kind is held, in the reader's words: {text}"
        );
        assert!(
            !text.contains("boss workflow publish"),
            "and names no publish: {text}"
        );
    }

    /// THE 09b354e7 CASE: a packet pinned to v2, whose step carries the
    /// fields v2 declared (none), is NOT dispatched under the active
    /// row's block when that row's step declares different fields — the
    /// run would be briefed for a contract its pinned step does not
    /// have. Refused before the claim, naming the step, both versions
    /// and the convert that moves the packet.
    #[tokio::test]
    async fn a_pinned_step_whose_fields_differ_from_the_active_row_is_refused() {
        let mut packet = packet_without_projection();
        packet["workflow_version"] = json!(2);
        packet["steps"][1]["fields"] = json!([]);
        let mut row = row_with_block();
        row["version"] = json!(11);
        row["steps"][1]["fields"] = json!([
            { "name": "evidence", "field_type": "text", "required": true },
        ]);
        let (base, log) = stub(packet, row, false).await;
        let err = dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            None,
            None,
            &Overrides::default(),
            false,
            "claude@algedonic.dev",
            "emp-david",
            "h",
            BriefSource::Rendered,
        )
        .await
        .expect_err("refused");
        let text = format!("{err:#}");
        assert!(text.contains("step `build`"), "{text}");
        assert!(text.contains("v2") && text.contains("v11"), "{text}");
        assert!(
            text.contains(&format!("boss job convert {} --to v11", &PACKET[..8])),
            "{text}"
        );
        let writes = log
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _, _)| m != "GET")
            .count();
        assert_eq!(writes, 0, "nothing claimed, nothing filed");
    }

    /// The packet, declaring the paths its change will touch.
    fn packet_declaring(paths: &[&str]) -> Value {
        let mut p = packet_without_projection();
        p["metadata"]["paths"] = json!(paths);
        p
    }

    /// The packet, declaring that its deliverable lives in a tenant repo.
    fn packet_in(tenant_repo: Value) -> Value {
        let mut p = packet_without_projection();
        p["metadata"][TENANT_REPO_KEY] = tenant_repo;
        p
    }

    /// The same row, its `build` step dispatched to a STEP-lane
    /// profile — one whose deliverable is the step itself.
    fn row_with_analyst_block() -> Value {
        let mut r = row_with_block();
        r["steps"][1]["agent"]["profile"] = json!("analyst");
        r
    }

    /// The tenant repo the live instances file serves — read, never
    /// typed, so this test follows the estate rather than a literal.
    fn served_repo() -> crate::brief::TenantSource {
        let text =
            std::fs::read_to_string(repo().join(crate::brief::INSTANCES)).expect("instances.toml");
        crate::brief::tenant_sources(&text)
            .into_iter()
            .next()
            .expect("an instance serves a tenant repo")
    }

    /// THE TENANT LANE (design fd8b5143, backlog 6a34e9bc). A packet
    /// whose deliverable is a tenant repo was refused for a car-lane
    /// profile (10b07b73) — correctly, since the builder's brief is
    /// entirely this tree's gate — and nothing built it instead, so
    /// 86f32b7d ran twice (4c158269, ed63e78b) and landed nothing. The
    /// same dispatch now BRIEFS it: claimed, filed and printed as the
    /// tenant builder, in the tenant lane, with the repo and the ref the
    /// instance declares on the run for `--report` to read, no worktree
    /// of this tree, and none of the car lane's gate facts.
    #[tokio::test]
    async fn a_car_lane_dispatch_of_a_tenant_repo_packet_is_briefed_in_the_tenant_lane() {
        let served = served_repo();
        let (base, log) = stub(packet_in(json!(served.repo)), row_with_block(), false).await;
        let d = dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            None,
            None,
            &Overrides::default(),
            false,
            "claude@algedonic.dev",
            "emp-david",
            "h",
            BriefSource::Rendered,
        )
        .await
        .expect("briefed, not refused");
        assert_eq!(d.run_id, RUN);
        assert_eq!(
            d.isolation,
            Some(Isolation::Shared),
            "no worktree of this tree: {:?}",
            d.isolation
        );
        let calls = log.calls.lock().unwrap().clone();
        assert!(
            calls
                .iter()
                .any(|(m, p, _)| m == "POST" && p.ends_with("/claim")),
            "the step is claimed: {calls:?}"
        );
        let filed = &calls
            .iter()
            .find(|(m, p, _)| m == "POST" && p == "/api/jobs")
            .expect("the run is filed")
            .2;
        assert!(
            filed["title"]
                .as_str()
                .is_some_and(|t| t.starts_with("tenant-builder run:")),
            "{filed}"
        );
        assert_eq!(filed["metadata"][TENANT_REPO_KEY], served.repo.as_str());
        assert_eq!(filed["metadata"][TENANT_REF_KEY], served.reference.as_str());
        let brief = filed["metadata"]["brief"].as_str().unwrap();
        assert!(brief.contains("# Tenant builder rules"), "{brief}");
        assert!(
            brief.contains("== THE INVARIANTS — for the `tenant` lane"),
            "{brief}"
        );
        assert!(brief.contains(&served.repo), "names the repo: {brief}");
        assert!(!brief.contains("# Builder rules"), "{brief}");
        assert!(
            !brief.contains("gate uid"),
            "no car-lane gate facts: {brief}"
        );
        assert!(
            d.prompt.contains("Requested isolation: shared"),
            "{}",
            d.prompt
        );
    }

    /// A CAR HELD AT `review` DISPATCHES A REVIEWER (backlog bc9ef34f,
    /// 2026-09-30). `boss dispatch <car>` refused with "step review of
    /// ship-a-change declares no agent block", so every adversarial
    /// review was a bare `boss job file --kind agent-run` sitting at
    /// `briefed` until a hand closed it (23 read TROUBLED on
    /// 2026-09-29). The block is read off the PLATFORM BUNDLE's own
    /// ship-a-change row and projected onto the car's review step the
    /// way admission projects it, so this test follows the row rather
    /// than a literal. What the run is told is the reviewer's document
    /// — ending on `boss review` inside its run — without a worktree.
    /// And the run it files is one `boss release <car> --review <run>`
    /// accepts once it records a RELEASE at the car's head
    /// (`review_verdict::vouches`), while the car's builder run is
    /// still refused by the same check.
    const BUILDER_RUN: &str = "0b1d2c3e-0000-4000-8000-00000000000b";

    /// The block the PLATFORM BUNDLE's ship-a-change row declares on
    /// `review` — read, never typed, so the tests follow the row.
    fn review_block() -> boss_jobs::agent_spec::AgentSpec {
        boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
            .expect("the platform bundle parses")
            .iter()
            .find(|w| w.kind == "ship-a-change")
            .and_then(|w| w.steps.iter().find(|s| s.title == "review"))
            .and_then(|s| s.agent.clone())
            .expect("ship-a-change's review step declares an agent block")
    }

    /// A parked car at `review`, the block projected onto the step the
    /// way admission projects it, held for `hold` when one is given.
    fn car_at_review(hold: Option<&str>) -> Value {
        let mut review_md = json!({ "authority_role": "platform-admin" });
        if let Some(h) = hold {
            review_md["hold"] = json!(h);
        }
        for (k, v) in boss_jobs::agent_spec::projection(&review_block()) {
            review_md[k] = v;
        }
        json!({
            "id": PACKET,
            "kind": "ship-a-change",
            "title": "fix/a-trust-boundary-change",
            "status": "open",
            "priority": "standard",
            "opened_on": "2026-09-30",
            "metadata": { "branch": "fix/a-trust-boundary-change", "agent_run": BUILDER_RUN },
            "steps": [
                { "id": "s-gate", "spec_slug": "gate", "status": "completed", "metadata": {} },
                { "id": "s-review", "spec_slug": "review", "status": "ready",
                  "title": "Open for review", "metadata": review_md },
            ],
        })
    }

    #[tokio::test]
    async fn a_car_held_at_review_dispatches_a_reviewer_briefed_to_record_its_verdict() {
        let block = review_block();
        let mut car = car_at_review(Some("adversarial review of a trust-boundary change"));
        car["steps"][1]["metadata"]["hold_sha"] = json!("a".repeat(40));
        car["steps"][1]["metadata"]["supporting_record"] =
            json!({"nested": ["keep", "every", "byte"]});
        let mut expected_claim = car["steps"][1].clone();
        expected_claim["status"] = json!("active");
        let (base, log) = stub(car.clone(), row_with_block(), false).await;
        let d = dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            None,
            None,
            &Overrides::default(),
            false,
            "claude@algedonic.dev",
            "emp-david",
            "h",
            BriefSource::Rendered,
        )
        .await
        .expect("a reviewer run is opened, not refused");
        assert_eq!(d.run_id, RUN);
        assert_eq!(
            d.isolation,
            Some(Isolation::Shared),
            "a reviewer builds nothing in this tree: {:?}",
            d.isolation
        );
        let calls = log.calls.lock().unwrap().clone();
        assert!(
            calls
                .iter()
                .any(|(m, p, _)| m == "POST" && p.ends_with("/steps/s-review/claim")),
            "the review step is claimed: {calls:?}"
        );
        let filed = calls
            .iter()
            .find(|(m, p, _)| m == "POST" && p == "/api/jobs")
            .expect("the run is filed")
            .2
            .clone();
        assert_eq!(
            filed["metadata"]["claim_receipt"], expected_claim,
            "copy the claim door receipt in full, not a reconstructed head"
        );
        assert_eq!(filed["kind"], RUN_KIND);
        assert_eq!(filed["metadata"]["step"], "review");
        assert_eq!(filed["metadata"]["effort"], block.effort.as_str());
        let brief = filed["metadata"]["brief"].as_str().unwrap();
        assert!(brief.contains("# Reviewer rules"), "{brief}");
        assert!(
            brief.contains(
                "BOSS_AGENT_RUN=<your run id> boss review <car> --verdict release|changes \
                 --findings-file"
            ),
            "the brief ends the run on its recorded verdict: {brief}"
        );
        assert!(!brief.contains("# Builder rules"), "{brief}");
        assert!(d.prompt.contains(RUN), "the prompt names the run to export");

        // The run this dispatch filed, once `boss review` has written
        // a RELEASE at the car's head onto it, is one the release door
        // accepts — and the car's builder run, recording the same
        // verdict, is not.
        const HEAD: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
        let verdict = crate::review_verdict::review_record(
            &car,
            HEAD,
            crate::review_verdict::RELEASE,
            "read the diff; nothing blocks",
            "2026-09-30T16:00:00Z",
        );
        let mut run = filed.clone();
        run["id"] = json!(RUN);
        run["metadata"][crate::review_verdict::REVIEW_KEY] = verdict.clone();
        assert_eq!(
            crate::review_verdict::vouches(&run, &car, HEAD),
            Ok(()),
            "boss release <car> --review <this run> accepts a dispatched reviewer's verdict"
        );
        let mut builder = run.clone();
        builder["id"] = json!(BUILDER_RUN);
        let refused = crate::review_verdict::vouches(&builder, &car, HEAD)
            .expect_err("the builder's own run is still no review");
        assert!(refused.contains("built this car"), "{refused}");
        // The run it filed names the car it was opened on, so its
        // verdict cannot vouch for another car (review 0545d1b1).
        assert_eq!(filed["metadata"]["packet"], PACKET);
        let mut elsewhere = car.clone();
        elsewhere["id"] = json!("0ther000-0000-4000-8000-000000000000");
        let mut for_elsewhere = run.clone();
        for_elsewhere["metadata"][crate::review_verdict::REVIEW_KEY] =
            crate::review_verdict::review_record(
                &elsewhere,
                HEAD,
                crate::review_verdict::RELEASE,
                "x",
                "2026-09-30T16:00:00Z",
            );
        assert!(
            crate::review_verdict::vouches(&for_elsewhere, &elsewhere, HEAD).is_err(),
            "a run opened on one car vouches for no other"
        );
        // The car's builder run is in front of the reviewer, which the
        // rules tell it never to close (review 0545d1b1 item 5).
        assert!(brief.contains(BUILDER_RUN), "{brief}");
    }

    /// A REVIEW STEP WITH NO HOLD IS NOT DISPATCHED (review 0545d1b1).
    /// Every car's `review` step carries the reviewer block, held or
    /// not, and an unheld car boards on depth within minutes: a
    /// reviewer claimed there spends a run on a verdict nothing waits
    /// for, and holds a step the conductor is about to complete. So the
    /// refusal comes before the claim, and names why.
    #[tokio::test]
    async fn a_review_aboard_an_open_train_is_refused_before_the_claim() {
        let train_id = "01234567-1234-4234-8234-012345678901";
        let trains = vec![json!({"id":train_id,"kind":"pr-train","status":"open",
            "metadata":{"boarded_jobs":[PACKET]}})];
        let (base, log) = stub_racing_with_trains(
            car_at_review(Some("too late")),
            row_with_block(),
            false,
            Some(None),
            0,
            0,
            false,
            trains,
        )
        .await;
        let error = dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            Some("review"),
            None,
            &Overrides::default(),
            false,
            "claude@algedonic.dev",
            "emp-david",
            "h",
            BriefSource::Rendered,
        )
        .await
        .expect_err("aboard review is refused");
        assert!(format!("{error:#}").contains(train_id), "{error:#}");
        assert_eq!(writes_of(&log), 0);
    }

    #[tokio::test]
    async fn a_review_step_with_no_hold_is_refused_before_the_claim() {
        let (base, log) = stub(car_at_review(None), row_with_block(), false).await;
        let err = dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            None,
            None,
            &Overrides::default(),
            false,
            "claude@algedonic.dev",
            "emp-david",
            "h",
            BriefSource::Rendered,
        )
        .await
        .expect_err("an unheld review is refused");
        let text = format!("{err:#}");
        assert!(text.contains("no hold"), "{text}");
        assert!(text.contains("nothing claimed, nothing filed"), "{text}");
        assert_eq!(writes_of(&log), 0, "nothing claimed, nothing filed");
    }

    /// The reviewer a car's review step was LAST dispatched to.
    const PRIOR_REVIEWER: &str = "a0c2fb5f-0000-4000-8000-0000000000a0";

    /// A held car at `review` whose step names [`PRIOR_REVIEWER`], which
    /// recorded `verdict` at `reviewed`; the hold stands at `"1" * 40`.
    async fn decided_car_stub(verdict: &'static str, reviewed: String) -> (String, Log) {
        let car = car_at_review(Some("adversarial review of a trust-boundary change"));
        decided_car_stub_for(car, verdict, reviewed).await
    }

    /// [`decided_car_stub`] over a car the caller shaped first.
    async fn decided_car_stub_for(
        car: Value,
        verdict: &'static str,
        reviewed: String,
    ) -> (String, Log) {
        decided_car_stub_with(car, verdict, reviewed, false).await
    }

    /// …and, when `released`, with the finished claim then freed by the
    /// patch `boss step release` sends (backlog 091ed832).
    async fn decided_car_stub_with(
        mut car: Value,
        verdict: &'static str,
        reviewed: String,
        released: bool,
    ) -> (String, Log) {
        car["steps"][1]["metadata"]["hold_sha"] = json!("1".repeat(40));
        car["steps"][1]["metadata"]["agent_run"] = json!(PRIOR_REVIEWER);
        if released {
            let patch = crate::steps::release_patch(&car["steps"][1], "freed", None, "t1");
            for (k, v) in patch.as_object().unwrap() {
                car["steps"][1]["metadata"][k] = v.clone();
            }
        }
        let prior = json!({
            "id": PRIOR_REVIEWER, "kind": "agent-run", "status": "closed",
            "metadata": {
                "packet": PACKET, "step": "review",
                "review": crate::review_verdict::review_record(
                    &car, &reviewed, verdict,
                    "B1 (blocking): rebase onto main keeping census_api.", "t"),
            },
        });
        let row = row_with_block();
        let run: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        serve(move |method, path, target, body| match (method, path) {
            ("GET", "/api/jobs/assignments") => no_urgent_work(),
            ("GET", "/api/agents") => ("200 OK", live_agents().to_string()),
            ("GET", p) if p == format!("/api/jobs/{PACKET}") => ("200 OK", car.to_string()),
            ("GET", p) if p == format!("/api/jobs/{PRIOR_REVIEWER}") => {
                ("200 OK", prior.to_string())
            }
            ("GET", "/api/tenant/edit-level") => (
                "200 OK",
                json!({ "edit_level": Value::Null, "manifest": "t.toml" }).to_string(),
            ),
            ("GET", "/api/jobs") => ("200 OK", json!({ "data": [], "total": 0 }).to_string()),
            ("GET", p) if p.starts_with("/api/workflows/") => ("200 OK", row.to_string()),
            ("POST", p) if p.ends_with("/claim") => {
                ("200 OK", json!({ "status": "active" }).to_string())
            }
            ("POST", "/api/jobs") => {
                let mut filed = body.clone();
                filed["id"] = json!(RUN);
                filed["steps"] = json!([
                    { "id": "run-briefed", "spec_slug": "briefed", "status": "ready",
                      "metadata": { "authority_role": "platform-admin" } },
                    unplaced_building(),
                ]);
                *run.lock().unwrap() = Some(filed);
                ("201 Created", json!({ "id": RUN }).to_string())
            }
            ("GET", p) if p == format!("/api/jobs/{RUN}") => match run.lock().unwrap().clone() {
                Some(r) => ("200 OK", r.to_string()),
                None => ("404 Not Found", "no such job".into()),
            },
            ("PUT", p) if p.starts_with(&format!("/api/jobs/{RUN}/steps/")) => {
                kept_placement(&run, RUN, method, p, body).unwrap_or_else(|| run_step_put(body))
            }
            ("PATCH", p) if p.starts_with(&format!("/api/jobs/{RUN}/steps/")) => {
                stub_merge(&run, RUN, p, body);
                ("204 No Content", String::new())
            }
            ("PATCH", p) if p.starts_with(&format!("/api/jobs/{PACKET}/steps/")) => {
                ("204 No Content", String::new())
            }
            _ => ("404 Not Found", format!("unstubbed {method} {target}")),
        })
        .await
    }

    async fn dispatch_review(base: &str, force: bool) -> Result<Dispatched> {
        dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            base,
            &repo(),
            PACKET,
            Some("review"),
            None,
            &Overrides::default(),
            force,
            "claude@algedonic.dev",
            "emp-david",
            "h",
            BriefSource::Rendered,
        )
        .await
    }

    /// A REVIEW ALREADY JUDGED AT AN UNMOVED HEAD IS NOT DISPATCHED AGAIN
    /// (backlog 80d1c8f5). Measured 2026-10-18: review run a0c2fb5f had
    /// asked for CHANGES on car d94dbcc9 at head 215460a2, and `boss
    /// dispatch <car> --step review` opened run f47ce7de at that same
    /// head, which spent ~123k tokens confirming the same blocking
    /// finding. Refused before the claim, naming the review, its head and
    /// the rework it asked for; a RELEASE at the head is decided too, and
    /// names the release that is owed instead.
    #[tokio::test]
    async fn a_review_dispatch_at_a_head_its_last_review_already_judged_is_refused() {
        for (verdict, owed) in [
            (
                "changes",
                "B1 (blocking): rebase onto main keeping census_api.",
            ),
            ("release", "boss release"),
        ] {
            let (base, log) = decided_car_stub(verdict, "1".repeat(40)).await;
            let err = dispatch_review(&base, false)
                .await
                .expect_err("a decided head is refused");
            let text = format!("{err:#}");
            for want in [
                PRIOR_REVIEWER,
                "11111111",
                owed,
                "--force",
                "nothing claimed",
            ] {
                assert!(text.contains(want), "{verdict}: {want:?} in {text}");
            }
            assert_eq!(
                writes_of(&log),
                0,
                "{verdict}: nothing claimed, nothing filed"
            );
        }
    }

    /// …AND A FREED CLAIM DOES NOT REOPEN A DECIDED HEAD (backlog
    /// 091ed832). `boss step release` on the finished review nulls the
    /// step's `agent_run` and keeps the run as `released.from_run`; this
    /// door read `agent_run` alone, so after the release a second reviewer
    /// was admitted at the unmoved head the first had already judged.
    #[tokio::test]
    async fn a_review_dispatch_after_a_step_release_at_a_decided_head_is_refused() {
        let car = car_at_review(Some("adversarial review of a trust-boundary change"));
        let (base, log) = decided_car_stub_with(car, "changes", "1".repeat(40), true).await;
        let err = dispatch_review(&base, false)
            .await
            .expect_err("a decided head is refused after its claim was freed");
        let text = format!("{err:#}");
        for want in [PRIOR_REVIEWER, "11111111", "--force", "nothing claimed"] {
            assert!(text.contains(want), "{want:?} in {text}");
        }
        assert_eq!(writes_of(&log), 0, "nothing claimed, nothing filed");
    }

    #[tokio::test]
    async fn a_decided_review_does_not_deny_the_native_claim_it_keeps() {
        let actor = "claude@algedonic.dev";
        let mut car = car_at_review(Some("adversarial review of a trust-boundary change"));
        let step = &mut car["steps"][1];
        step["job_id"] = json!(PACKET);
        step["status"] = json!("active");
        step["assignee_id"] = json!(actor);
        step["metadata"]["agent_run"] = json!(PRIOR_REVIEWER);
        let original = serde_json::to_string(&json!({
            "version": 1, "actor": actor, "request_id": uuid::Uuid::new_v4(),
            "station": {"name": "company", "id": "company-row"},
            "selected": {"job_id": PACKET, "step_id": "s-review"}, "claimed_step": step,
        }))
        .unwrap();
        let pulled = Pulled {
            walk: json!({"station":"company", "receipt_json":original, "run_id":RUN}),
            registered: None,
        };
        let (base, log) = decided_car_stub_for(car, "changes", "1".repeat(40)).await;
        let err = super::dispatch_to(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            Some("review"),
            Some(&pulled),
            &Overrides::default(),
            false,
            None,
            actor,
            "emp-david",
            "h",
            BriefSource::Rendered,
            None,
        )
        .await
        .expect_err("the decided review still refuses");
        let text = format!("{err:#}");
        assert!(text.contains("review is already decided"), "{text}");
        assert!(text.contains("did not release"), "{text}");
        assert!(
            text.contains(&format!("boss job get {PRIOR_REVIEWER}")),
            "{text}"
        );
        assert!(!text.contains("nothing claimed"), "{text}");
        assert_eq!(writes_of(&log), 0, "keeps the existing claim and run edge");
    }

    /// …EXCEPT A FREED RELEASE, WHICH IS OWED A FRESH REVIEW (backlog
    /// 1f3f000d). Car b09cabc8 as the jobs API answered it 2026-11-29: run
    /// 37ed65c7 recorded RELEASE at 3e8a9d23, the head its operator STOP
    /// holds; David released the review STEP at 16:22Z and ordered a
    /// re-review at that head, nominated to another agent. The yard read
    /// "no reviewer has been dispatched", the release rule had no run to
    /// act on, and this door refused the review as decided, so only
    /// `--force` passed. Admitted without it, the run names no override,
    /// and the reservation and the hold reach no write.
    #[tokio::test]
    async fn a_review_dispatch_after_a_step_release_of_a_release_is_admitted() {
        let mut car = car_at_review(Some("placed by its own builder seat"));
        let md = &mut car["steps"][1]["metadata"];
        md[boss_jobs::car::OPERATOR_STOP] = json!(true);
        md[boss_jobs::car::RELEASER] = json!("emp-david");
        md["hold_placed_at_head"] = json!("1".repeat(40));
        md["auto_release"] = json!({ "outcome": "refused", "review": PRIOR_REVIEWER });
        md["nomination_requested"] = json!({ "assignee_id": "agent-claude", "at": "t2" });
        car["steps"][1]["assignee_id"] = json!("agent-claude");
        let (base, log) = decided_car_stub_with(car, "release", "1".repeat(40), true).await;
        if let Err(e) = dispatch_review(&base, false).await {
            panic!("a freed RELEASE is owed a fresh review: {e:#}");
        }
        let calls = log.calls.lock().unwrap().clone();
        let filed = calls
            .iter()
            .find(|(m, p, _)| m == "POST" && p == "/api/jobs")
            .map(|(_, _, b)| b.clone())
            .expect("the run is filed");
        assert!(filed["metadata"].get("rereview").is_none(), "{filed}");
        for (method, path, body) in &calls {
            for key in ["hold", "hold_sha", "operator_stop", "releaser", "release"] {
                assert!(
                    method == "GET"
                        || path == "/api/jobs"
                        || (body.get(key).is_none() && body["metadata"].get(key).is_none()),
                    "{method} {path} writes {key}: {body}"
                );
            }
        }
    }

    /// …and a MOVED head is a fresh review: the repair re-gated the car,
    /// the hold now stands at a head no reviewer has read, so the
    /// dispatch is admitted as before and records no override.
    #[tokio::test]
    async fn a_review_dispatch_at_a_moved_head_is_admitted() {
        let (base, log) = decided_car_stub("changes", "2".repeat(40)).await;
        dispatch_review(&base, false)
            .await
            .expect("a head the last review did not read is reviewed afresh");
        let calls = log.calls.lock().unwrap().clone();
        let filed = calls
            .iter()
            .find(|(m, p, _)| m == "POST" && p == "/api/jobs")
            .map(|(_, _, b)| b.clone())
            .expect("the run is filed");
        assert!(filed["metadata"].get("rereview").is_none(), "{filed}");
    }

    /// `--force` re-reviews a decided head ON THE RECORD: the run packet
    /// names the review it overrides, its verdict and the head.
    #[tokio::test]
    async fn a_forced_review_of_a_decided_head_records_the_override() {
        let (base, log) = decided_car_stub("changes", "1".repeat(40)).await;
        dispatch_review(&base, true)
            .await
            .expect("forced past the decided head");
        let calls = log.calls.lock().unwrap().clone();
        let filed = calls
            .iter()
            .find(|(m, p, _)| m == "POST" && p == "/api/jobs")
            .map(|(_, _, b)| b.clone())
            .expect("the run is filed");
        assert_eq!(
            filed["metadata"]["rereview"],
            json!({ "review": PRIOR_REVIEWER, "head": "1".repeat(40), "verdict": "changes" })
        );
    }

    /// A RELEASE ALREADY SPENT IS NOT A RELEASE OWED (review b01eec95 B1).
    /// The conductor's own road (car_release.rs, re-review 6c1788dc B2,
    /// pinned there by
    /// a_fresh_review_after_a_failed_boarding_check_at_the_release_head_releases):
    /// review run R released the car at H, the boarding check then failed
    /// at H, and the conductor re-held the car AT H asking for "boss
    /// review, then boss release --review" while the step still names R as
    /// its `agent_run`. The release door refuses R's release again
    /// (`released_already`), so this door must admit the fresh review —
    /// refusing it named a release the release door refuses, and the two
    /// doors pointed at each other until `--force` recorded a misleading
    /// `rereview`. The id compares without case, as `released_already`'s
    /// does.
    #[tokio::test]
    async fn a_fresh_review_after_a_failed_boarding_check_at_the_release_head_is_admitted() {
        for named_as in [PRIOR_REVIEWER.to_string(), PRIOR_REVIEWER.to_uppercase()] {
            let h = "1".repeat(40);
            let mut car = car_at_review(Some(
                "conductor re-judge at 111111111111: its release names review run a0c2fb5f, \
                 which does not vouch for this head (executor); boss review, then boss release \
                 --review",
            ));
            car["steps"][1]["metadata"][boss_jobs::car::RELEASE] = json!({
                "sha": h, "review": named_as, "by": "emp-david", "at": "t0",
            });
            let (base, log) = decided_car_stub_for(car, "release", h).await;
            if let Err(e) = dispatch_review(&base, false).await {
                panic!("{named_as}: refused the conductor's own road: {e:#}");
            }
            let calls = log.calls.lock().unwrap().clone();
            let filed = calls
                .iter()
                .find(|(m, p, _)| m == "POST" && p == "/api/jobs")
                .map(|(_, _, b)| b.clone())
                .expect("the run is filed");
            assert!(filed["metadata"].get("rereview").is_none(), "{filed}");
        }
    }

    /// The CHANGES refusal is runnable as printed (review b01eec95 N1): it
    /// names the car's own item for the repair dispatch, and the `--hold`
    /// it asks the re-gate for carries the hold's own reason, since `boss
    /// gate --hold` takes one.
    #[tokio::test]
    async fn a_changes_refusal_names_the_item_and_the_hold_reason() {
        let mut car = car_at_review(Some("adversarial review of a trust-boundary change"));
        car["metadata"][boss_jobs::car::BACKLOG_ITEM] =
            json!("80d1c8f5-8e6c-470e-9828-a34ddd8ebb40");
        let (base, _log) = decided_car_stub_for(car, "changes", "1".repeat(40)).await;
        let text = format!(
            "{:#}",
            dispatch_review(&base, false)
                .await
                .expect_err("a decided head is refused")
        );
        for want in [
            "boss dispatch 80d1c8f5",
            "--hold 'adversarial review of a trust-boundary change'",
        ] {
            assert!(text.contains(want), "{want:?} in {text}");
        }
        assert!(!text.contains("<its item>"), "{text}");
    }

    /// THE REFUSAL POINTS WHERE OPTION A POINTS (backlog c851ed24, review
    /// fe7b1b1e F4). Since bd331d38 a car needing a review BEFORE it
    /// boards is a trust boundary — its ITEM is marked and the gate then
    /// holds it — and `boss gate` refuses a `--hold` no rule requires;
    /// every other car is reviewed after it lands. "Hold the car first
    /// (boss hold)" said the opposite of coordinator rule 3: a door and
    /// its rule saying two things.
    #[test]
    fn the_unheld_review_refusal_names_the_landed_review_and_the_mark() {
        let car = car_at_review(None);
        let step = &car["steps"][1];
        let why = unheld_review_refusal("ship-a-change", "review", step)
            .expect("an unheld review step is refused");
        assert!(
            why.contains("--step landed-review"),
            "names where an unheld car's review is owed: {why}"
        );
        assert!(
            why.contains("boss mark"),
            "names the mark for a review before boarding: {why}"
        );
        assert!(
            !why.contains("boss hold"),
            "no longer advises the hold coordinator rule 3 retired: {why}"
        );
        assert!(why.contains("nothing claimed, nothing filed"), "{why}");
    }

    #[test]
    fn malformed_review_gate_envelope_does_not_refuse_an_owed_adversarial_review() {
        for poison in [json!({}), json!(null)] {
            let mut held = car_at_review(Some("David only"));
            assert!(unheld_review_refusal("ship-a-change", "review", &held["steps"][1]).is_none());
            held["steps"][1]["metadata"]["gate_submission"] = poison;
            assert!(
                unheld_review_refusal("ship-a-change", "review", &held["steps"][1]).is_none(),
                "a raw held car still owes its review"
            );
        }
    }

    #[test]
    fn malformed_review_gate_envelope_does_not_hide_a_reheld_cars_owed_repair() {
        let head = "1".repeat(40);
        let reviewer = "fae63341-0000-4000-8000-000000000000";
        for poison in [json!({}), json!(null)] {
            let mut held = car_at_review(Some("David only"));
            held["steps"][1]["metadata"]["hold_sha"] = json!(head);
            held["steps"][1]["metadata"]["agent_run"] = json!(reviewer);
            held["steps"][1]["metadata"][boss_jobs::car::RELEASE] =
                json!({"sha":head,"review":"another-review"});
            let run = json!({"id":reviewer,"kind":"agent-run","metadata":{"packet":held["id"],"step":"review","review":crate::review_verdict::review_record(&held,&head,"changes","repair this head","t")}});
            assert!(
                repair_owed_at_head(
                    &held,
                    &run,
                    boss_jobs::car_release::hold_sha(&held).unwrap_or("")
                )
                .is_ok(),
                "valid held repair fixture"
            );
            held["steps"][1]["metadata"]["gate_submission"] = poison;
            assert!(
                repair_owed_at_head(
                    &held,
                    &run,
                    boss_jobs::car_release::hold_sha(&held).unwrap_or("")
                )
                .is_ok(),
                "malformed envelope does not free a reheld car"
            );
        }
    }

    /// A repo no instance serves has nowhere to land — tenant main is
    /// an instance's, reached only through merge-tenant-main — so the
    /// packet is refused before the claim, naming what IS served.
    #[tokio::test]
    async fn a_tenant_repo_no_instance_serves_is_refused_before_the_claim() {
        let (base, log) = stub(
            packet_in(json!("nobody/not-an-instance")),
            row_with_block(),
            false,
        )
        .await;
        let err = dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            None,
            None,
            &Overrides::default(),
            false,
            "claude@algedonic.dev",
            "emp-david",
            "h",
            BriefSource::Rendered,
        )
        .await
        .expect_err("refused");
        let text = format!("{err:#}");
        assert!(text.contains("nobody/not-an-instance"), "{text}");
        assert!(text.contains(crate::brief::INSTANCES), "{text}");
        assert!(
            text.contains(&served_repo().repo),
            "names what is served: {text}"
        );
        assert!(text.contains("nothing claimed, nothing filed"), "{text}");
        assert_eq!(writes_of(&log), 0, "nothing claimed, nothing filed");
    }

    /// A step-lane profile ships no car, so where the deliverable lives
    /// is not its question: the same packet is dispatched as any other.
    #[tokio::test]
    async fn a_step_lane_dispatch_of_a_tenant_repo_packet_is_admitted() {
        let (base, _log) = stub(
            packet_in(json!("david/algedonic-llc")),
            row_with_analyst_block(),
            false,
        )
        .await;
        let d = dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            None,
            None,
            &Overrides::default(),
            false,
            "claude@algedonic.dev",
            "emp-david",
            "h",
            BriefSource::Handed {
                prompt: "p",
                session: None,
            },
        )
        .await
        .expect("dispatched");
        assert_eq!(d.run_id, RUN);
    }

    /// The pure verdict, every arm. A packet declaring nothing is this
    /// tree's (every packet before this car). A declaration the door
    /// cannot read is refused in the car lane rather than read as
    /// absent — a clean door that never looked is the shape 7b7e0529
    /// removed from the landed-work door.
    #[test]
    fn the_venue_verdict_reads_the_declaration_and_the_lane() {
        let sources = vec![crate::brief::TenantSource {
            instance: "prod".into(),
            repo: "acme/acme-co".into(),
            reference: "main".into(),
        }];
        let v = |profile: &str, lane: &str, job: &Value| {
            venue("39d0b528", "build", profile, lane, job, &sources)
        };
        let this_tree = |profile: &str| Venue {
            profile: profile.into(),
            tenant: None,
        };
        let none = packet_without_projection();
        let tenant = packet_in(json!("acme/acme-co"));

        // This tree: a car-lane packet declaring nothing, and a step
        // lane whatever it declares — unchanged.
        assert_eq!(v("builder", "car", &none), Ok(this_tree("builder")));
        assert_eq!(v("analyst", "step", &tenant), Ok(this_tree("analyst")));
        assert_eq!(
            v("analyst", "step", &packet_in(json!(7))),
            Ok(this_tree("analyst"))
        );

        // A served tenant repo: a car-lane block is briefed as the
        // tenant builder; a tenant-lane block keeps its own profile.
        let tenant_venue = |profile: &str| Venue {
            profile: profile.into(),
            tenant: Some(sources[0].clone()),
        };
        assert_eq!(
            v("builder", "car", &tenant),
            Ok(tenant_venue(TENANT_BUILDER_PROFILE))
        );
        assert_eq!(
            v(TENANT_BUILDER_PROFILE, "tenant", &tenant),
            Ok(tenant_venue(TENANT_BUILDER_PROFILE))
        );

        // A tenant-lane block with no repo named has nothing to build in.
        let why = v(TENANT_BUILDER_PROFILE, "tenant", &none).expect_err("refused");
        assert!(
            why.contains(&format!("metadata.{TENANT_REPO_KEY}")),
            "{why}"
        );
        assert!(why.contains("acme/acme-co"), "names what is served: {why}");

        // A repo no instance serves has nowhere to land.
        let why = v("builder", "car", &packet_in(json!("other/repo"))).expect_err("refused");
        assert!(
            why.contains("other/repo") && why.contains("no instance"),
            "{why}"
        );

        for unreadable in [json!(""), json!("  "), json!(7), json!(["acme/acme-co"])] {
            let p = packet_in(unreadable.clone());
            for (profile, lane) in [("builder", "car"), (TENANT_BUILDER_PROFILE, "tenant")] {
                let why = v(profile, lane, &p)
                    .expect_err(&format!("{unreadable} must refuse, not read as absent"));
                assert!(why.contains("cannot be read"), "{why}");
            }
        }
        // A JSON null is how the metadata PATCH DELETES a key, so a
        // null that survives is read as no declaration.
        assert_eq!(
            v("builder", "car", &packet_in(Value::Null)),
            Ok(this_tree("builder"))
        );
    }

    /// ONE READER FOR BOTH VERBS (CLAUDE.md 9a): `boss brief` asks the
    /// same [`venue_in`] the dispatch does, over the same checkout, so a
    /// human briefing a tenant packet reads the tenant lane the agent
    /// will — and a repo no instance serves is refused by both.
    #[test]
    fn the_brief_and_the_dispatch_read_one_venue_off_the_checkout() {
        let served = served_repo();
        let tenant = packet_in(json!(served.repo));
        let v = venue_in(&repo(), &tenant, "build", "builder").expect("admitted");
        assert_eq!(v.profile, TENANT_BUILDER_PROFILE);
        assert_eq!(v.tenant, Some(served));
        let plain =
            venue_in(&repo(), &packet_without_projection(), "build", "builder").expect("admitted");
        assert_eq!(plain.profile, "builder");
        assert_eq!(plain.tenant, None);
        assert!(
            venue_in(
                &repo(),
                &packet_in(json!("nobody/else")),
                "build",
                "builder"
            )
            .is_err()
        );
    }

    /// A delivered tenant run, as `--report` reads it: dispatched with
    /// the instance's repo and ref, `building` completed `delivered`.
    fn tenant_run(reported_status: &str) -> Value {
        let mut run = run_packet(reported_status);
        run["title"] = json!("tenant-builder run: A tenant change");
        run["metadata"][TENANT_REPO_KEY] = json!("acme/acme-co");
        run["metadata"][TENANT_REF_KEY] = json!("main");
        run["steps"][2]["metadata"]["result"] = json!("delivered");
        run
    }

    /// A passing receipt, rendered by the check itself over a fresh
    /// tenant — never a string typed to look like one.
    fn passing_check() -> String {
        let dir = boss_testing::scratch_dir("dispatch-tenant-receipt");
        crate::tenant::init("acme", Some(&dir)).expect("init");
        crate::tenant::check(&dir).render(&dir)
    }

    fn receipt(check: String) -> TenantReceipt {
        TenantReceipt {
            check,
            branch: "feat/a-tenant-change".into(),
            sha: "0123456789abcdef0123456789abcdef01234567".into(),
        }
    }

    /// THE TENANT RECEIPT DOOR, every arm (design fd8b5143, backlog
    /// 6a34e9bc). A tenant car has no gate, so a `delivered` tenant run
    /// lands on the check's own PASS or not at all; the refusal comes
    /// before any write and names the flags that carry the receipt.
    #[test]
    fn a_delivered_tenant_run_is_refused_a_report_without_a_passing_receipt() {
        let run = tenant_run("ready");
        let pass = receipt(passing_check());

        // Delivered, no receipt given and none on the packet.
        let why = tenant_receipt_verdict("5b1d2c3e", &run, None).expect_err("refused");
        assert!(why.contains("--tenant-check-file"), "{why}");
        assert!(why.contains("No receipt is on the packet"), "{why}");

        // A passing receipt is recorded, whole.
        let rec = tenant_receipt_verdict("5b1d2c3e", &run, Some(&pass))
            .expect("admitted")
            .expect("recorded");
        assert_eq!(rec["check"], pass.check.as_str());
        assert_eq!(rec["branch"], "feat/a-tenant-change");
        assert_eq!(rec["sha"], pass.sha.as_str());

        // One an earlier report put on the packet stands for a retry.
        let mut held = run.clone();
        held["metadata"][TENANT_RECEIPT_KEY] = rec.clone();
        assert_eq!(tenant_receipt_verdict("5b1d2c3e", &held, None), Ok(None));
        // ...unless what is held does not pass.
        held["metadata"][TENANT_RECEIPT_KEY]["check"] = json!("it passed, trust me");
        let why = tenant_receipt_verdict("5b1d2c3e", &held, None).expect_err("refused");
        assert!(why.contains("does not stand"), "{why}");

        // A FAIL, a short sha, and a branch that IS the ref are refused.
        let fail = pass.check.replace("— PASS", "— FAIL");
        for (bad, says) in [
            (receipt(fail), "not a passing"),
            (
                TenantReceipt {
                    sha: "0123456".into(),
                    ..pass.clone()
                },
                "full commit sha",
            ),
            (
                TenantReceipt {
                    branch: "main".into(),
                    ..pass.clone()
                },
                "merge-tenant-main",
            ),
        ] {
            let why = tenant_receipt_verdict("5b1d2c3e", &run, Some(&bad)).expect_err("refused");
            assert!(why.contains(says), "{says}: {why}");
        }

        // Before the terminal, nothing is demanded yet.
        let mut building = tenant_run("pending");
        building["steps"][2] = json!({ "id": "run-building", "spec_slug": "building", "status": "active", "metadata": {} });
        assert_eq!(
            tenant_receipt_verdict("5b1d2c3e", &building, None),
            Ok(None)
        );

        // A BOSS run needs none, and is refused one it cannot hold.
        let boss = run_packet("ready");
        assert_eq!(tenant_receipt_verdict("5b1d2c3e", &boss, None), Ok(None));
        let why = tenant_receipt_verdict("5b1d2c3e", &boss, Some(&pass)).expect_err("refused");
        assert!(why.contains("not a tenant-builder run"), "{why}");
    }

    /// The door on the wire: refused, a delivered tenant run's report
    /// writes NOTHING — no handback, no `reported`, no cost row; given a
    /// passing receipt it lands, with the receipt on the packet and the
    /// tenant branch on the finish record.
    #[tokio::test]
    async fn a_tenant_report_lands_only_on_a_copied_pass() {
        let report = Report {
            summary: "tenant handback".into(),
            spend_usd: None,
            meter: None,
            tokens: Some(Tokens::Total(1000)),
        };
        let at = "2026-09-24T23:00:00Z".parse().unwrap();

        let (base, log) = report_stub(tenant_run("ready")).await;
        let err = report_with_receipt_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            RUN,
            &report,
            None,
            None,
            &crate::dispatch_worker::NoWorker,
            "claude@algedonic.dev",
            at,
        )
        .await
        .expect_err("refused");
        assert!(
            format!("{err:#}").contains("--tenant-check-file"),
            "{err:#}"
        );
        assert_eq!(writes_of(&log), 0, "nothing recorded");

        let pass = receipt(passing_check());
        let (base, log) = report_stub(tenant_run("ready")).await;
        report_with_receipt_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            RUN,
            &report,
            Some(&pass),
            None,
            &crate::dispatch_worker::NoWorker,
            "claude@algedonic.dev",
            at,
        )
        .await
        .expect("lands");
        let calls = log.calls.lock().unwrap().clone();
        let patch = &calls
            .iter()
            .find(|(m, p, _)| m == "PATCH" && p.ends_with("/metadata"))
            .expect("the handback is on the packet")
            .2;
        assert_eq!(patch[TENANT_RECEIPT_KEY]["check"], pass.check.as_str());
        assert!(
            calls
                .iter()
                .any(|(m, p, _)| m == "PUT" && p.ends_with("/steps/run-reported")),
            "`reported` completed: {calls:?}"
        );
        let rec = &calls
            .iter()
            .find(|(m, _, _)| m == "POST")
            .expect("the finish is recorded")
            .2;
        assert_eq!(rec["outcome"], "success");
        assert_eq!(rec["branch"], "feat/a-tenant-change");
    }

    fn writes_of(log: &Log) -> usize {
        log.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _, _)| m != "GET")
            .count()
    }

    fn asked_the_level(log: &Log) -> bool {
        log.calls
            .lock()
            .unwrap()
            .iter()
            .any(|(m, p, _)| m == "GET" && p.starts_with("/api/tenant/edit-level"))
    }

    /// THE HOSTING DOOR (a479faf7; design 01c3cc3f reader 3). A packet
    /// declaring `metadata.paths` above the instance's edit level is
    /// refused BEFORE the claim — nothing claimed, nothing filed — and
    /// the refusal names the first offending path, its tier and the
    /// level, in the same words the gate's lint prints.
    #[tokio::test]
    async fn a_packet_declaring_paths_above_the_edit_level_is_refused_before_the_claim() {
        let (base, log) = stub_at_level(
            packet_declaring(&["docs/a.md", "crates/core/boss-a/src/lib.rs"]),
            row_with_block(),
            false,
            Some(Some("tenants")),
        )
        .await;
        let err = dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            None,
            None,
            &Overrides::default(),
            false,
            "claude@algedonic.dev",
            "emp-david",
            "h",
            BriefSource::Rendered,
        )
        .await
        .expect_err("refused");
        let text = format!("{err:#}");
        assert!(text.contains("crates/core/boss-a/src/lib.rs"), "{text}");
        assert!(text.contains("edit level `tenants` (rank 3)"), "{text}");
        assert!(text.contains("`core` (rank 1)"), "{text}");
        assert!(text.contains("[meta] edit_level"), "names the fix: {text}");
        assert!(text.contains("nothing claimed, nothing filed"), "{text}");
        assert_eq!(writes_of(&log), 0, "nothing claimed, nothing filed");
    }

    #[tokio::test]
    async fn an_edit_level_refusal_after_a_native_claim_reports_the_handback() {
        let path = "crates/core/boss-a/src/lib.rs";
        let (base, log, packet, run) = half_open_stub(row_with_block(), |method, path, _| {
            (method == "GET" && path == EDIT_LEVEL_PATH)
                .then(|| ("200 OK", json!({"edit_level": "tenants"}).to_string()))
        })
        .await;
        packet.lock().unwrap()["metadata"][PATHS_KEY] = json!([path]);
        let pulled = native_claimed_pull(&packet);

        let error = dispatch_native_pull(&base, &pulled)
            .await
            .expect_err("the declared path exceeds the instance edit level");
        let refusal = format!("{error:#}");

        assert!(refusal.contains(path), "{refusal}");
        assert!(
            refusal.contains("edit level `tenants` (rank 3)"),
            "{refusal}"
        );
        assert!(refusal.contains("no run was filed"), "{refusal}");
        assert!(refusal.contains("claim is handed back"), "{refusal}");
        assert!(refusal.contains("RELEASED"), "{refusal}");
        assert_eq!(packet.lock().unwrap()["steps"][1]["status"], "ready");
        assert!(run.lock().unwrap().is_none());
        assert!(!asked(&log, "POST", "/claim"));
        assert!(!refusal.contains("nothing claimed"), "{refusal}");
    }

    /// The same declaration under a level that admits it is dispatched
    /// as any other packet.
    #[tokio::test]
    async fn a_packet_declaring_paths_within_the_edit_level_is_dispatched() {
        let (base, log) = stub_at_level(
            packet_declaring(&["docs/a.md", "crates/tenants/boss-acme-engine/src/main.rs"]),
            row_with_block(),
            false,
            Some(Some("tenants")),
        )
        .await;
        let d = dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            None,
            None,
            &Overrides::default(),
            false,
            "claude@algedonic.dev",
            "emp-david",
            "h",
            BriefSource::Handed {
                prompt: "p",
                session: None,
            },
        )
        .await
        .expect("dispatched");
        assert_eq!(d.run_id, RUN);
        assert!(asked_the_level(&log));
    }

    /// A packet that declares no paths is admitted WITHOUT reading the
    /// level — the gate decides on the diff — and an instance that
    /// declares no level (null) or has no level door (404, a server
    /// from before this car) admits a declared scope: no level is no
    /// door, never a level that admits nothing.
    #[tokio::test]
    async fn no_declared_paths_or_no_declared_level_admits_the_dispatch() {
        let (base, log) = stub_at_level(
            packet_without_projection(),
            row_with_block(),
            false,
            Some(Some("data")),
        )
        .await;
        let handed = BriefSource::Handed {
            prompt: "p",
            session: None,
        };
        dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            None,
            None,
            &Overrides::default(),
            false,
            "claude@algedonic.dev",
            "emp-david",
            "h",
            handed,
        )
        .await
        .expect("no paths declared: the gate decides");
        assert!(!asked_the_level(&log), "no paths, no level read");

        for level in [Some(None), None] {
            let (base, log) = stub_at_level(
                packet_declaring(&["crates/core/boss-a/src/lib.rs"]),
                row_with_block(),
                false,
                level,
            )
            .await;
            dispatch_at(
                &crate::sor_client::machine_client().unwrap(),
                &base,
                &repo(),
                PACKET,
                None,
                None,
                &Overrides::default(),
                false,
                "claude@algedonic.dev",
                "emp-david",
                "h",
                handed,
            )
            .await
            .unwrap_or_else(|e| panic!("level {level:?} enforces nothing: {e:#}"));
            assert!(asked_the_level(&log));
        }
    }

    /// A step someone else holds is a refusal naming the holder, and
    /// no run is filed for it.
    #[tokio::test]
    async fn a_held_step_is_refused_and_no_run_is_filed() {
        let (base, log) = stub(packet_without_projection(), row_with_block(), true).await;
        let err = dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            Some("build"),
            None,
            &Overrides::default(),
            false,
            "claude@algedonic.dev",
            "emp-david",
            "h",
            BriefSource::Rendered,
        )
        .await
        .expect_err("refused");
        let text = format!("{err:#}");
        assert!(text.contains("emp-someone"), "{text}");
        assert!(text.contains("claiming `build`"), "{text}");
        let filed = log
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|(m, p, _)| m == "POST" && p == "/api/jobs");
        assert!(!filed, "no run for a step this actor does not hold");
        assert!(
            !text.contains("boss step release"),
            "someone else's hold is not the caller's to release: {text}"
        );
    }

    /// A STEP THE CALLER ITSELF HOLDS ACTIVE NAMES THE RELEASE (backlog
    /// 5487223c, part 1; review d20a3b4c of car bcbabd38). The claim door
    /// takes a READY step from the coordinator's nomination and never an
    /// ACTIVE one, so `boss dispatch --launch` onto a step the coordinator
    /// has already claimed is refused 409 naming the coordinator as the
    /// holder — and the hand-over, a release first, was said only in a
    /// code comment. The refusal now says it, with the command.
    #[tokio::test]
    async fn a_step_the_caller_holds_active_is_refused_naming_the_release() {
        let (base, log) = stub(packet_without_projection(), row_with_block(), true).await;
        let err = dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            Some("build"),
            None,
            &Overrides::default(),
            false,
            // The stub's 409 names `emp-someone` as the holder: here that
            // is the caller.
            "emp-someone",
            "emp-david",
            "h",
            BriefSource::Rendered,
        )
        .await
        .expect_err("refused");
        let text = format!("{err:#}");
        assert!(text.contains("claiming `build`"), "{text}");
        assert!(
            text.contains(&format!(
                "boss step release {} --step build --why",
                &PACKET[..8]
            )),
            "{text}"
        );
        let filed = log
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|(m, p, _)| m == "POST" && p == "/api/jobs");
        assert!(!filed, "still nothing filed");
        assert!(
            !text.contains("boss job get"),
            "a step with no run on it names no run to read: {text}"
        );
    }

    /// THE RELEASE HINT NAMES THE RUN ON THE STEP (backlog f80d8024;
    /// review 96d0f631 of car 135a4668). The usual way a caller comes to
    /// hold a step ACTIVE is a plain `boss dispatch`, which claims it AND
    /// files a run whose id it writes on the step as `agent_run`. A hint
    /// that says only "release, then dispatch again" sends the caller to
    /// clear that edge — orphaning the run until a silence rule settles
    /// it, and, if its agent is still working, putting two executors on
    /// one step: the case `boss step release`'s own doc says to read the
    /// run first for. The refusal names the run and the read.
    #[tokio::test]
    async fn a_held_step_with_a_run_on_it_names_the_run_before_the_release() {
        const ON_STEP: &str = "7c4e1a92-5d3b-4f0e-9a61-0b8d2e4f6a13";
        let mut packet = packet_without_projection();
        packet["steps"][1]["status"] = json!("active");
        packet["steps"][1]["assignee_id"] = json!("emp-someone");
        packet["steps"][1]["metadata"]["agent_run"] = json!(ON_STEP);
        let (base, log, stored, _) = half_open_stub(row_with_block(), |m, p, _| match (m, p) {
            ("GET", p) if p == format!("/api/jobs/{ON_STEP}") => Some((
                "200 OK", edge_run(ON_STEP, "closed", "completed").to_string(),
            )),
            ("POST", p) if p.ends_with("/steps/s-build/claim") => Some((
                "409 Conflict", json!({ "error": "step already claimed or not claimable", "holder": "emp-someone", "status": "active" }).to_string(),
            )),
            _ => None,
        }).await;
        *stored.lock().unwrap() = packet;
        let err = dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            Some("build"),
            None,
            &Overrides::default(),
            false,
            "emp-someone",
            "emp-david",
            "h",
            BriefSource::Rendered,
        )
        .await
        .expect_err("refused");
        let text = format!("{err:#}");
        assert!(
            text.contains(&format!("run {} is on it", &ON_STEP[..8])),
            "{text}"
        );
        // The read names the FULL id (backlog 0a76509e): `boss job get`
        // resolves a short id only among the newest open packets, so an
        // old run — the stale case where releasing is right — would
        // answer no match. The short form stays in the prose for reading.
        assert!(
            text.contains(&format!("read it first: boss job get {ON_STEP}.")),
            "{text}"
        );
        assert!(text.contains("two executors on one step"), "{text}");
        // The release is still named — after the read, never instead of it.
        let read_at = text.find("boss job get").unwrap();
        let release_at = text
            .find(&format!(
                "boss step release {} --step build --why",
                &PACKET[..8]
            ))
            .expect(&text);
        assert!(read_at < release_at, "the read comes first: {text}");
        let filed = log
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|(m, p, _)| m == "POST" && p == "/api/jobs");
        assert!(!filed, "still nothing filed");
    }

    /// Who is "the caller" in the 409's holder: the login it signs as,
    /// or the registered id that login is an alias of — the claim door
    /// stores the id for its own claimant, so a coordinator signing as
    /// `claude@algedonic.dev` holds the step as `agent-claude`.
    #[test]
    fn the_holder_is_the_caller_in_either_spelling() {
        let agents = live_agents();
        let rows = agents["data"].as_array().unwrap();
        assert!(holder_is_caller("agent-claude", "agent-claude", &[]));
        assert!(holder_is_caller(
            "agent-claude",
            "claude@algedonic.dev",
            rows
        ));
        assert!(holder_is_caller(
            "claude@algedonic.dev",
            "agent-claude",
            rows
        ));
        assert!(!holder_is_caller(
            "agent-codex",
            "claude@algedonic.dev",
            rows
        ));
        assert!(!holder_is_caller(
            "agent-claude",
            "claude@algedonic.dev",
            &[]
        ));
    }

    /// The 409's holder and status, read off the refusal the claim
    /// returned; nothing for any other failure.
    #[test]
    fn the_claim_refusal_names_its_holder() {
        let refused = anyhow::anyhow!(
            "jobs api POST /api/jobs/x/steps/y/claim -> 409 Conflict: {}",
            json!({"error": "step already claimed or not claimable", "holder": "agent-claude",
                   "status": "active", "retryable": false})
        )
        .context("claiming `build` on 5487223c as agent-claude FOR agent-codex");
        assert_eq!(
            claim_refusal(&refused),
            Some(("agent-claude".to_string(), "active".to_string()))
        );
        let other = anyhow::anyhow!("jobs api POST /x -> 403 Forbidden: {{\"holder\":\"a\"}}");
        assert_eq!(claim_refusal(&other), None);
    }

    /// A packet whose fix a MERGED car already carries is refused
    /// before anything is claimed or filed (a7837d81).
    ///
    /// Measured 2026-09-19: d7fef617 and f47861a5 were each dispatched
    /// ~21 h and ~19 h after a car carrying their fix had merged, and
    /// the first run was spent entirely re-deriving landed work. Both
    /// cars named their packet correctly; both were still open at
    /// `Proven in prod`, so `ship-a-change` never reached `merged` and
    /// the rule that closes the item never fired. The refusal is read
    /// off that car, never off the tree.
    #[tokio::test]
    async fn a_packet_a_merged_car_already_names_is_refused_before_the_claim() {
        let landed = json!({
            "data": [{
                "id": "b8c4267f-0000-0000-0000-000000000000",
                "status": "open",
                "metadata": {
                    "backlog_item": PACKET,
                    "branch": "fix/an-answered-ops-request-records-its-exit",
                    "merged": "true",
                    "merge_ref": "60d95aadf8bb",
                },
            }],
            "total": 1,
        });
        let packet = packet_without_projection();
        let (base, log) = serve(move |method, path, target, _body| match (method, path) {
            ("GET", p) if p == format!("/api/jobs/{PACKET}") => ("200 OK", packet.to_string()),
            ("GET", "/api/tenant/edit-level") => (
                "200 OK",
                json!({ "edit_level": Value::Null, "manifest": "t.toml" }).to_string(),
            ),
            ("GET", "/api/jobs") => ("200 OK", landed.to_string()),
            _ => ("404 Not Found", format!("unstubbed {method} {target}")),
        })
        .await;
        let err = dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            Some("build"),
            None,
            &Overrides::default(),
            false,
            "claude@algedonic.dev",
            "emp-david",
            "h",
            BriefSource::Rendered,
        )
        .await
        .expect_err("refused");
        let text = format!("{err:#}");
        assert!(text.contains("ALREADY ON MAIN"), "{text}");
        assert!(text.contains("60d95aadf8bb"), "{text}");
        assert!(text.contains("boss prove"), "{text}");
        let calls = log.calls.lock().unwrap().clone();
        assert!(
            !calls
                .iter()
                .any(|(m, p, _)| p.ends_with("/claim") || (m == "POST" && p == "/api/jobs")),
            "nothing claimed and nothing filed: {calls:?}"
        );
    }

    /// …and `--force` is the operator saying the packet asks for more
    /// than that car carried: the same packet dispatches, and the run
    /// is filed. Without this the refusal would be a wall rather than
    /// a door, and the next builder would work around it.
    #[tokio::test]
    async fn force_dispatches_the_same_packet_and_files_the_run() {
        let landed = json!({
            "data": [{
                "id": "b8c4267f-0000-0000-0000-000000000000",
                "status": "open",
                "metadata": { "backlog_item": PACKET, "branch": "fix/x", "merged": "true" },
            }],
            "total": 1,
        });
        let (base, log) = {
            let row = row_with_block();
            let packet = packet_without_projection();
            let run: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
            serve(move |method, path, target, body| match (method, path) {
                ("GET", "/api/jobs/assignments") => no_urgent_work(),
                ("GET", p) if p == format!("/api/jobs/{PACKET}") => ("200 OK", packet.to_string()),
                ("GET", "/api/tenant/edit-level") => (
                    "200 OK",
                    json!({ "edit_level": Value::Null, "manifest": "t.toml" }).to_string(),
                ),
                ("GET", "/api/jobs") => ("200 OK", landed.to_string()),
                ("GET", "/api/workflows/backlog-item") => ("200 OK", row.to_string()),
                ("GET", "/api/agents") => ("200 OK", live_agents().to_string()),
                ("POST", p) if p.ends_with("/claim") => {
                    ("200 OK", json!({ "status": "active" }).to_string())
                }
                ("POST", "/api/jobs") => {
                    let mut filed = body.clone();
                    filed["id"] = json!(RUN);
                    filed["steps"] = json!([
                        { "id": "run-briefed", "spec_slug": "briefed", "status": "ready",
                          "metadata": { "authority_role": "platform-admin" } },
                        unplaced_building(),
                    ]);
                    *run.lock().unwrap() = Some(filed);
                    ("201 Created", json!({ "id": RUN }).to_string())
                }
                ("GET", p) if p == format!("/api/jobs/{RUN}") => {
                    match run.lock().unwrap().clone() {
                        Some(r) => ("200 OK", r.to_string()),
                        None => ("404 Not Found", "no such job".into()),
                    }
                }
                ("PUT", p) if p.starts_with(&format!("/api/jobs/{RUN}/steps/")) => {
                    kept_placement(&run, RUN, method, p, body).unwrap_or_else(|| run_step_put(body))
                }
                ("PATCH", p) if p.starts_with(&format!("/api/jobs/{RUN}/steps/")) => {
                    stub_merge(&run, RUN, p, body);
                    ("204 No Content", String::new())
                }
                // The run edge (dd6d44b7): dispatch writes `agent_run`
                // onto the step it claimed, on every path including
                // this one, so a forced dispatch stubs it too.
                ("PATCH", p) if p.ends_with("/steps/s-build/metadata") => {
                    ("204 No Content", String::new())
                }
                _ => ("404 Not Found", format!("unstubbed {method} {target}")),
            })
            .await
        };
        dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            Some("build"),
            None,
            &Overrides::default(),
            true,
            "claude@algedonic.dev",
            "emp-david",
            "h",
            BriefSource::Rendered,
        )
        .await
        .expect("forced past the landed car");
        let calls = log.calls.lock().unwrap().clone();
        assert!(
            calls
                .iter()
                .any(|(m, p, _)| m == "POST" && p == "/api/jobs"),
            "the run is filed: {calls:?}"
        );
        // Forced, the cars are still READ — a car owed a repair is
        // briefed as one (f2b4385a) — and only the refusal is skipped.
        assert!(
            calls
                .iter()
                .any(|(m, p, _)| m == "GET" && p == &cars_for_item_query(PACKET)),
            "--force skips the refusal, never the read that judges a repair: {calls:?}"
        );
        assert!(
            calls.iter().any(|(m, p, _)| {
                m == "GET" && p == &format!("{}&full=true&offset=0", cars_for_item_query(PACKET))
            }),
            "forced dispatch still briefs the closing car's evidence: {calls:?}"
        );
    }

    /// A packet standing at `prove-delivery` (c84fffc5, 154092f7), the way
    /// item a74d06d3 stood on 2026-11-29: its build completed with
    /// `disposition`, and the next step reads the live system back.
    fn packet_at_prove_delivery(disposition: &str) -> Value {
        let mut packet = packet_without_projection();
        packet["steps"] = json!([
            { "id": "s-triage", "spec_slug": "triage", "status": "completed", "metadata": {} },
            { "id": "s-build", "spec_slug": "build", "status": "completed",
              "metadata": { "disposition": disposition } },
            { "id": "s-prove", "spec_slug": "prove-delivery", "kind": "task", "status": "ready",
              "title": "Prove the tenant delivery",
              "metadata": { "authority_role": "platform-admin", "agent_profile": "analyst",
                            "agent_model": "opus-5[1m]", "agent_budget_usd": 2,
                            "agent_effort": "medium" } },
        ]);
        packet
    }

    /// A merged car naming [`PACKET`], open or closed.
    fn landed_car(id: &str, branch: &str, status: &str) -> Value {
        let mut car = json!({
            "id": id, "kind": "ship-a-change", "status": status,
            "metadata": { "backlog_item": PACKET, "branch": branch,
                          "merged": "true", "merge_ref": "d57acd5f6b77" },
        });
        if status == "closed" {
            car["metadata"]["outcome"] = json!("merged");
        }
        car
    }

    const CLOSED_CAR: &str = "f1be66f5-0000-4000-8000-000000000000";

    fn the_closed_car() -> Value {
        landed_car(CLOSED_CAR, "fix/hourly-train-departures-9de8d190", "closed")
    }

    async fn dispatch_step_of(base: &str, slug: &str) -> Result<Dispatched> {
        dispatch_to_with_content(
            &crate::sor_client::machine_client().unwrap(),
            base,
            &repo(),
            PACKET,
            Some(slug),
            None,
            &Overrides::default(),
            false,
            None,
            "claude@algedonic.dev",
            "emp-david",
            "h",
            BriefSource::Rendered,
            None,
            None,
            |_| Ok("1".repeat(40)),
        )
        .await
    }

    /// A packet and the cars every list read answers, to a dispatch that
    /// goes no further than the doors: an admitted one meets an unstubbed
    /// claim, so a test that expects a refusal cannot pass on it.
    async fn judged_only(packet: Value, cars: Vec<Value>) -> (String, Log) {
        let listed = json!({ "data": cars, "total": cars.len() });
        serve(move |method, path, target, _body| match (method, path) {
            ("GET", p) if p == format!("/api/jobs/{PACKET}") => ("200 OK", packet.to_string()),
            ("GET", "/api/tenant/edit-level") => (
                "200 OK",
                json!({ "edit_level": Value::Null, "manifest": "t.toml" }).to_string(),
            ),
            ("GET", "/api/jobs") if target.contains("%22partial_item%22") => {
                ("200 OK", json!({ "data": [], "total": 0 }).to_string())
            }
            ("GET", "/api/jobs") => ("200 OK", listed.to_string()),
            _ => ("404 Not Found", format!("unstubbed {method} {target}")),
        })
        .await
    }

    fn nothing_claimed_or_filed(log: &Log) {
        let calls = log.calls.lock().unwrap().clone();
        assert!(
            !calls
                .iter()
                .any(|(m, p, _)| p.ends_with("/claim") || (m == "POST" && p == "/api/jobs")),
            "nothing claimed and nothing filed: {calls:?}"
        );
    }

    /// THE REFUSAL READS THE CAR'S STATUS (backlog c84fffc5). Measured
    /// 2026-11-18: item 4e0feea0's car 99138061 had merged, proved and
    /// CLOSED, and the refusal said it was "still open because its proof
    /// has not completed" and to run `boss prove`, which refuses a closed
    /// car. `boss car unland` refuses one too. So for a closed car neither
    /// is printed, and the step that holds the item is named instead.
    #[tokio::test]
    async fn a_build_whose_car_closed_is_refused_naming_the_step_that_holds_the_item() {
        let (base, log) = judged_only(packet_without_projection(), vec![the_closed_car()]).await;
        let err = dispatch_step_of(&base, "build")
            .await
            .expect_err("landed work is not built again");
        let text = format!("{err:#}");
        assert!(text.contains("ALREADY ON MAIN"), "{text}");
        assert!(text.contains("f1be66f5"), "{text}");
        assert!(text.contains("d57acd5f6b77"), "{text}");
        assert!(text.contains("is closed (outcome merged)"), "{text}");
        assert!(
            text.contains("`build` (Build the change, ready)"),
            "the step that holds the item: {text}"
        );
        assert!(text.contains("--force"), "{text}");
        for wrong in ["still open", "boss prove fix/", "boss car unland"] {
            assert!(!text.contains(wrong), "{wrong:?} is false here: {text}");
        }
        nothing_claimed_or_filed(&log);
    }

    /// …and an item naming a closed car AND a landed one whose proof still
    /// stands is held by the OPEN one, whichever the list answered first:
    /// that proof is what would close it.
    #[tokio::test]
    async fn an_open_landed_car_is_the_one_the_refusal_names() {
        let open = landed_car(
            "b8c4267f-0000-4000-8000-000000000000",
            "fix/unproved",
            "open",
        );
        let (base, log) =
            judged_only(packet_without_projection(), vec![the_closed_car(), open]).await;
        let err = dispatch_step_of(&base, "build")
            .await
            .expect_err("landed work is not built again");
        let text = format!("{err:#}");
        assert!(text.contains("boss prove fix/unproved"), "{text}");
        assert!(text.contains("still open"), "{text}");
        nothing_claimed_or_filed(&log);
    }

    /// A DELIVERY READ BACK IS NOT A BUILD (backlog c84fffc5, 154092f7).
    /// Measured 2026-11-17 on 4e0feea0 and 2026-11-20 on a74d06d3 and
    /// a4ec365b: the car had merged and closed, the item stood at a ready
    /// `prove-delivery`, and the landed-work door refused that step as
    /// work already on main, so no door but `--force` could reach the one
    /// step that closes the item.
    #[tokio::test]
    async fn a_delivery_read_back_is_dispatched_past_its_landed_car() {
        let (base, log, packet, _run) =
            half_open_stub(row_with_block(), |method, path, _| match (method, path) {
                ("GET", "/api/jobs") => Some((
                    "200 OK",
                    json!({ "data": [the_closed_car()], "total": 1 }).to_string(),
                )),
                _ => None,
            })
            .await;
        *packet.lock().unwrap() = packet_at_prove_delivery("delivered");
        let prompt = dispatch_step_of(&base, "prove-delivery")
            .await
            .expect("a read-back builds nothing, so landed work is no reason to refuse it")
            .prompt;
        assert!(
            prompt.contains(&CLOSED_CAR[..8]),
            "the landed car stays in the brief as context:\n{prompt}"
        );
        let calls = log.calls.lock().unwrap().clone();
        assert!(
            calls
                .iter()
                .any(|(m, p, _)| m == "POST" && p.ends_with("/steps/s-prove/claim")),
            "the read-back step is claimed: {calls:?}"
        );
    }

    /// …and an OPEN car is no reason either, nor is it this run's repair:
    /// the in-flight door brakes a second BUILD, and a REPAIR section
    /// would tell an analyst reading the live system to adopt a branch.
    /// Both edges, owed a repair or not, readable or not.
    #[tokio::test]
    async fn a_delivery_read_back_is_neither_refused_nor_briefed_as_a_cars_repair() {
        for (label, key, verdict, fail) in [
            ("owed", boss_jobs::car::BACKLOG_ITEM, "changes", None),
            ("not owed", boss_jobs::car::BACKLOG_ITEM, "release", None),
            (
                "unread",
                boss_jobs::car::BACKLOG_ITEM,
                "changes",
                Some(format!("/api/jobs/{HELD_CAR}")),
            ),
            (
                "partial owed",
                boss_jobs::car::PARTIAL_ITEM,
                "changes",
                None,
            ),
            (
                "partial listing unread",
                boss_jobs::car::PARTIAL_ITEM,
                "changes",
                Some(format!("{}&offset=0", open_partial_cars_query(PACKET))),
            ),
        ] {
            let (base, log) = held_car_stub_of(
                packet_at_prove_delivery("delivered"),
                key,
                verdict,
                "1".repeat(40),
                Vec::new(),
                fail,
                None,
            )
            .await;
            let prompt = dispatch_step_of(&base, "prove-delivery")
                .await
                .unwrap_or_else(|e| panic!("{label}: refused a read-back: {e:#}"))
                .prompt;
            assert!(!prompt.contains("== REPAIR"), "{label}: {prompt}");
            let calls = log.calls.lock().unwrap().clone();
            let filed = calls
                .iter()
                .find(|(m, p, _)| m == "POST" && p == "/api/jobs")
                .map(|(_, _, b)| b.clone())
                .expect("the run is filed");
            assert!(
                filed["metadata"].get("repair").is_none(),
                "{label}: {filed}"
            );
        }
    }

    /// The step and disposition the exemption names are the protocol's own
    /// (CLAUDE.md §9a): rename either in the row and this fails, rather
    /// than the doors refusing every read-back again in silence.
    #[test]
    fn the_read_back_step_is_the_protocols_own() {
        let row: toml::Value = toml::from_str(
            &std::fs::read_to_string(repo().join("infra/platform/workflows/backlog-item.toml"))
                .unwrap(),
        )
        .unwrap();
        let workflow = row["workflow"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["kind"].as_str() == Some(READ_BACK_KIND))
            .expect("the kind");
        let step = workflow["step"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["title"].as_str() == Some(READ_BACK_SLUG))
            .expect("the read-back step");
        assert_eq!(
            step["ready_when"].as_str().unwrap(),
            format!(
                "steps.{build}.done AND steps.{build}.metadata.disposition = \"{DELIVERED}\"",
                build = boss_jobs::car::BUILD_SLUG
            )
        );
    }

    /// THE EXEMPTION IS THE RECORD'S, NOT THE STEP NAME'S: a packet whose
    /// build did not complete as `delivered` has no delivery to read back,
    /// so a step called `prove-delivery` on it is judged like any other.
    /// So is every other step of a delivered item, and the same slug on
    /// another kind of packet.
    #[tokio::test]
    async fn only_a_delivered_items_read_back_passes_the_landed_work_door() {
        let undelivered = packet_at_prove_delivery("stale");
        let mut unbuilt = packet_at_prove_delivery("delivered");
        unbuilt["steps"][1]["status"] = json!("active");
        let mut unrecorded = packet_at_prove_delivery("delivered");
        unrecorded["steps"][1]["metadata"] = json!({});
        let mut other_kind = packet_at_prove_delivery("delivered");
        other_kind["kind"] = json!("user-feedback");
        let mut at_triage = packet_at_prove_delivery("delivered");
        at_triage["steps"][0]["status"] = json!("ready");
        let mut rebuilt = packet_at_prove_delivery("delivered");
        rebuilt["steps"][1]["status"] = json!("ready");
        for (label, packet, slug) in [
            (
                "a build that closed otherwise",
                undelivered,
                "prove-delivery",
            ),
            ("a build not completed", unbuilt, "prove-delivery"),
            ("a build with no disposition", unrecorded, "prove-delivery"),
            ("another kind of packet", other_kind, "prove-delivery"),
            ("the item's triage", at_triage, "triage"),
            ("the item's build", rebuilt, "build"),
        ] {
            let (base, log) = judged_only(packet, vec![the_closed_car()]).await;
            let err = dispatch_step_of(&base, slug)
                .await
                .expect_err("landed work is not dispatched again");
            let text = format!("{err:#}");
            assert!(text.contains("ALREADY ON MAIN"), "{label}: {text}");
            nothing_claimed_or_filed(&log);
        }
    }

    const HELD_CAR: &str = "ff1b7a35-ed93-4cb9-a1b8-d24050c21836";
    const CAR_REVIEWER: &str = "fae63341-0c72-4d81-9e44-368f51d2a3ed";

    /// The stub for a packet whose fix is an OPEN car held at the dock,
    /// reviewed by [`CAR_REVIEWER`] with `verdict` at `reviewed`, while
    /// the hold stands at head `1…1`. The list read answers the car the
    /// way the list serves it — no step metadata — so the door must read
    /// the car itself to find its review.
    async fn held_car_stub(verdict: &'static str, reviewed: String) -> (String, Log) {
        held_car_stub_config(
            boss_jobs::car::BACKLOG_ITEM,
            verdict,
            reviewed,
            Vec::new(),
            None,
            None,
        )
        .await
    }

    async fn held_car_stub_runs(
        verdict: &'static str,
        reviewed: String,
        later: Vec<Value>,
    ) -> (String, Log) {
        held_car_stub_config(
            boss_jobs::car::BACKLOG_ITEM,
            verdict,
            reviewed,
            later,
            None,
            None,
        )
        .await
    }

    async fn held_car_stub_failing(
        verdict: &'static str,
        reviewed: String,
        fail: Option<String>,
    ) -> (String, Log) {
        held_car_stub_config(
            boss_jobs::car::BACKLOG_ITEM,
            verdict,
            reviewed,
            Vec::new(),
            fail,
            None,
        )
        .await
    }

    /// The same held car, answering its item as ONE PIECE of it
    /// (`partial_item`), the way car 5a1cbc09 answers 47601829 (backlog
    /// 390f9e55).
    async fn held_partial_car_stub(
        verdict: &'static str,
        reviewed: String,
        fail: Option<String>,
    ) -> (String, Log) {
        held_car_stub_config(
            boss_jobs::car::PARTIAL_ITEM,
            verdict,
            reviewed,
            Vec::new(),
            fail,
            None,
        )
        .await
    }

    // Later verdicts and failed reads share the same real HTTP fixture.
    // `key` is the item edge the car carries: the cars list answers it
    // only to the query that narrows on that key, as the server does.
    async fn held_car_stub_config(
        key: &'static str,
        verdict: &'static str,
        reviewed: String,
        later: Vec<Value>,
        fail: Option<String>,
        listing: Option<Value>,
    ) -> (String, Log) {
        let packet = packet_without_projection();
        held_car_stub_of(packet, key, verdict, reviewed, later, fail, listing).await
    }

    /// [`held_car_stub_config`] whose item stands where `packet` says.
    async fn held_car_stub_of(
        packet: Value,
        key: &'static str,
        verdict: &'static str,
        reviewed: String,
        later: Vec<Value>,
        fail: Option<String>,
        listing: Option<Value>,
    ) -> (String, Log) {
        let row = row_with_block();
        let head = "1".repeat(40);
        let listed = json!({
            "id": HELD_CAR, "kind": "ship-a-change", "status": "open",
            "metadata": { key: PACKET,
                          "branch": "fix/dispatch-launch-bases-the-worktree-on-fetched-origin-main",
                          "agent_run": "2f8f0316-3078-47bc-ac53-b93115e6c9dc" },
        });
        let mut car = listed.clone();
        let named = later
            .last()
            .and_then(|r| r.get("id"))
            .and_then(Value::as_str)
            .unwrap_or(CAR_REVIEWER)
            .to_string();
        car["steps"] = json!([{
            "id": "car-review", "spec_slug": "review", "title": boss_jobs::car::REVIEW,
            "status": "ready",
            "metadata": { "hold": "trust-boundary car (area mutating-verb)",
                          "hold_sha": head, "agent_run": named },
        }]);
        let reviewer = json!({
            "id": CAR_REVIEWER, "kind": "agent-run", "status": "closed",
            "opened_at": "2026-10-20T02:25:23.187018Z",
            "metadata": {
                "packet": HELD_CAR, "step": "review",
                "review": crate::review_verdict::review_record(
                    &car, &reviewed, verdict,
                    "B1 (blocking): the private ref lock races a concurrent fetch.", "t"),
            },
        });
        let runs: Vec<Value> = std::iter::once(reviewer).chain(later).collect();
        let run: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        serve(move |method, path, target, body| match (method, path) {
            ("GET", "/api/jobs/assignments") => no_urgent_work(),
            ("GET", _) if fail.as_deref() == Some(target) => (
                "500 Internal Server Error",
                "connection reset by peer".to_string(),
            ),
            ("GET", p) if p == format!("/api/jobs/{PACKET}") => ("200 OK", packet.to_string()),
            ("GET", p) if p == format!("/api/jobs/{HELD_CAR}") => ("200 OK", car.to_string()),
            ("GET", "/api/jobs") if target == review_runs_query(HELD_CAR) => (
                "200 OK",
                listing
                    .clone()
                    .unwrap_or_else(|| json!({ "data": runs.clone(), "total": runs.len() }))
                    .to_string(),
            ),
            ("GET", p)
                if runs
                    .iter()
                    .any(|r| p == format!("/api/jobs/{}", r["id"].as_str().unwrap())) =>
            {
                let r = runs
                    .iter()
                    .find(|r| p == format!("/api/jobs/{}", r["id"].as_str().unwrap()))
                    .unwrap();
                ("200 OK", r.to_string())
            }
            ("GET", "/api/tenant/edit-level") => (
                "200 OK",
                json!({ "edit_level": Value::Null, "manifest": "t.toml" }).to_string(),
            ),
            ("GET", "/api/jobs") if target.contains(&format!("%22{key}%22")) => (
                "200 OK",
                json!({ "data": [listed.clone()], "total": 1 }).to_string(),
            ),
            ("GET", "/api/jobs") => ("200 OK", json!({ "data": [], "total": 0 }).to_string()),
            ("GET", "/api/workflows/backlog-item") => ("200 OK", row.to_string()),
            ("GET", "/api/agents") => ("200 OK", live_agents().to_string()),
            ("POST", p) if p.ends_with("/claim") => {
                ("200 OK", json!({ "status": "active" }).to_string())
            }
            ("POST", "/api/jobs") => {
                let mut filed = body.clone();
                filed["id"] = json!(RUN);
                filed["steps"] = json!([
                    { "id": "run-briefed", "spec_slug": "briefed", "status": "ready",
                      "metadata": { "authority_role": "platform-admin" } },
                    unplaced_building(),
                ]);
                *run.lock().unwrap() = Some(filed);
                ("201 Created", json!({ "id": RUN }).to_string())
            }
            ("GET", p) if p == format!("/api/jobs/{RUN}") => match run.lock().unwrap().clone() {
                Some(r) => ("200 OK", r.to_string()),
                None => ("404 Not Found", "no such job".into()),
            },
            ("PUT", p) if p.starts_with(&format!("/api/jobs/{RUN}/steps/")) => {
                kept_placement(&run, RUN, method, p, body).unwrap_or_else(|| run_step_put(body))
            }
            ("PATCH", p) if p.contains("/steps/") => {
                stub_merge(&run, RUN, p, body);
                ("204 No Content", String::new())
            }
            _ => ("404 Not Found", format!("unstubbed {method} {target}")),
        })
        .await
    }

    /// A CHANGES VERDICT ON A PARTIAL CAR HAS A REPAIR ROUTE (backlog
    /// 390f9e55). Measured 2026-11-15: car 5a1cbc09 answers urgent item
    /// 47601829 as `partial_item` — one piece of it — and stood held at
    /// a6b3bd95 with review run 75a760c9's CHANGES, while the repair door
    /// found cars only through `backlog_item`. `boss dispatch 47601829`
    /// then saw no car at all, and briefed a fresh build of the whole item
    /// beside a car that could not board. The partial car is now the
    /// dispatch's REPAIR, without --force, exactly as a closing car is, and
    /// `boss brief` names it too: both callers share [`read_item_cars`].
    #[tokio::test]
    async fn a_partial_car_whose_review_asked_for_changes_is_dispatched_as_its_repair() {
        let (base, log) = held_partial_car_stub("changes", "1".repeat(40), None).await;
        let prompt = dispatch_held(&base)
            .await
            .expect("a CHANGES verdict on a partial car is a repair, not a fresh build")
            .prompt;
        let repair = prompt.find("== REPAIR").expect("the repair section");
        let invariants = prompt.find("== THE INVARIANTS").expect("the invariants");
        assert!(repair < invariants, "{prompt}");
        for want in [
            HELD_CAR,
            &"1".repeat(40),
            CAR_REVIEWER,
            "B1 (blocking): the private ref lock races a concurrent fetch.",
        ] {
            assert!(prompt.contains(want), "{want:?} in the brief:\n{prompt}");
        }
        let calls = log.calls.lock().unwrap().clone();
        let filed = calls
            .iter()
            .find(|(m, p, _)| m == "POST" && p == "/api/jobs")
            .map(|(_, _, b)| b.clone())
            .expect("the run is filed");
        assert_eq!(filed["metadata"]["repair"]["car"], json!(HELD_CAR));
        assert_eq!(filed["metadata"]["repair"]["review"], json!(CAR_REVIEWER));

        // The hand-run brief reads the same edge.
        let (base, _) = held_partial_car_stub("changes", "1".repeat(40), None).await;
        let http = crate::sor_client::machine_client().unwrap();
        let fetch = |path: String| {
            let (http, base) = (&http, base.as_str());
            async move { crate::sor_client::api_at(http, base, reqwest::Method::GET, &path, None).await }
        };
        let brief =
            crate::brief::repair_for(&json!({ "id": PACKET }), &fetch, |_| Ok("1".repeat(40)))
                .await
                .expect("judged");
        assert_eq!(brief.map(|r| r.car), Some(HELD_CAR.to_string()));
    }

    /// …and ONLY a repair. A partial car is one piece of its item, so an
    /// open one not owed a repair is no "already a car" refusal: the item
    /// may still owe its other pieces, and item 6bc062b1 alone stood with
    /// twelve open partial cars on 2026-11-15. Its dispatch goes on as a
    /// build, briefed with no REPAIR. A partial car whose repair could not
    /// be read is NOT "not owed" (review 097cb662 B1): unforced it
    /// refuses, naming the read, as a closing car's does.
    #[tokio::test]
    async fn a_partial_car_not_owed_a_repair_neither_refuses_nor_repairs() {
        for (verdict, reviewed) in [("release", "1".repeat(40)), ("changes", "2".repeat(40))] {
            let (base, log) = held_partial_car_stub(verdict, reviewed, None).await;
            let prompt = dispatch_held(&base)
                .await
                .expect("a partial car not owed a repair refuses nothing")
                .prompt;
            assert!(!prompt.contains("== REPAIR"), "{prompt}");
            let calls = log.calls.lock().unwrap().clone();
            let filed = calls
                .iter()
                .find(|(m, p, _)| m == "POST" && p == "/api/jobs")
                .map(|(_, _, b)| b.clone())
                .expect("the run is filed");
            assert!(filed["metadata"].get("repair").is_none(), "{filed}");
        }

        let failed = format!("/api/jobs/{HELD_CAR}");
        let (base, log) =
            held_partial_car_stub("changes", "1".repeat(40), Some(failed.clone())).await;
        let err = dispatch_held(&base)
            .await
            .expect_err("an unread repair refuses");
        let text = format!("{err:#}");
        assert!(text.contains(&failed), "{text}");
        assert!(text.contains(&HELD_CAR[..8]), "{text}");
        let calls = log.calls.lock().unwrap().clone();
        assert!(
            !calls
                .iter()
                .any(|(m, p, _)| p.ends_with("/claim") || (m == "POST" && p == "/api/jobs")),
            "nothing claimed and nothing filed: {calls:?}"
        );
    }

    /// The partial read is a count, not a page: a listing that answers
    /// fewer rows than its total holds an unread tail, which may be the
    /// car owed the repair, so it is never "no car". It is carried as an
    /// UNREAD judgement beside the cars, not as the read's error (review
    /// 2170bf0a B1): the closing cars were read, and they still judge.
    #[tokio::test]
    async fn a_partial_listing_with_an_unread_tail_is_not_read_as_no_car() {
        let read = read_item_cars(
            PACKET,
            |path: String| async move {
                Ok(Some(if path.contains("%22partial_item%22") {
                    json!({ "data": [], "total": 2 })
                } else {
                    json!({ "data": [], "total": 0 })
                }))
            },
            |_| bail!("no car was read"),
        )
        .await
        .expect("the closing cars were read");
        assert!(read.in_flight.is_none());
        let why = read.unread_partials.expect("an unread tail is said");
        assert!(why.contains("0 of 2"), "{why}");
    }

    /// A FAILED PARTIAL READ KEEPS THE LANDED VERDICT (review 2170bf0a
    /// B1). The partial read's `?` turned all of [`read_item_cars`] into
    /// `Err`, and the dispatch reads that `Err` as "nothing judged" and
    /// goes on — so an item whose closing car had LANDED was refused as
    /// ALREADY ON MAIN on origin/main and dispatched as a fresh build on
    /// the car, whenever the partial listing answered 5xx or left a tail.
    /// The landed door judges the closing cars it did read, first.
    #[tokio::test]
    async fn a_failed_partial_read_keeps_the_landed_verdict() {
        let landed = json!({
            "data": [{
                "id": "b8c4267f-0000-0000-0000-000000000000",
                "status": "open",
                "metadata": {
                    "backlog_item": PACKET,
                    "branch": "fix/an-answered-ops-request-records-its-exit",
                    "merged": "true",
                    "merge_ref": "60d95aadf8bb",
                },
            }],
            "total": 1,
        });
        for (label, status, body) in [
            (
                "a 503",
                "503 Service Unavailable",
                "upstream down".to_string(),
            ),
            (
                "an unread tail",
                "200 OK",
                json!({ "data": [], "total": 51 }).to_string(),
            ),
        ] {
            let packet = packet_without_projection();
            let landed = landed.clone();
            let (base, log) = serve(move |method, path, target, _body| match (method, path) {
                ("GET", p) if p == format!("/api/jobs/{PACKET}") => ("200 OK", packet.to_string()),
                ("GET", "/api/tenant/edit-level") => (
                    "200 OK",
                    json!({ "edit_level": Value::Null, "manifest": "t.toml" }).to_string(),
                ),
                ("GET", "/api/jobs") if target.contains("%22partial_item%22") => {
                    (status, body.clone())
                }
                ("GET", "/api/jobs") => ("200 OK", landed.to_string()),
                _ => ("404 Not Found", format!("unstubbed {method} {target}")),
            })
            .await;
            let text = format!(
                "{:#}",
                dispatch_held(&base)
                    .await
                    .expect_err("a landed closing car refuses whatever the partial read did")
            );
            assert!(text.contains("ALREADY ON MAIN"), "{label}: {text}");
            let calls = log.calls.lock().unwrap().clone();
            assert!(
                !calls
                    .iter()
                    .any(|(m, p, _)| p.ends_with("/claim") || (m == "POST" && p == "/api/jobs")),
                "{label}: nothing claimed and nothing filed: {calls:?}"
            );
        }
    }

    /// …and with no landed car, a partial listing that could not be read
    /// is NOT "no partial car" (review 2170bf0a B1): unforced it refuses,
    /// naming the read, as a per-car unread repair does, because the tail
    /// may hold a car owed a repair and a fresh build beside it is the
    /// duplicate 390f9e55 exists to stop. Forced, it is admitted with no
    /// REPAIR; and `boss brief`, which refuses nothing, says the line.
    #[tokio::test]
    async fn a_failed_partial_read_refuses_unforced_and_is_said_forced() {
        let failed = format!("{}&offset=0", open_partial_cars_query(PACKET));
        let (base, log) =
            held_partial_car_stub("changes", "1".repeat(40), Some(failed.clone())).await;
        let text = format!(
            "{:#}",
            dispatch_held(&base)
                .await
                .expect_err("an unread partial listing refuses unforced")
        );
        assert!(text.contains("open partial cars"), "{text}");
        assert!(text.contains("--force"), "{text}");
        let calls = log.calls.lock().unwrap().clone();
        assert!(
            !calls
                .iter()
                .any(|(m, p, _)| p.ends_with("/claim") || (m == "POST" && p == "/api/jobs")),
            "nothing claimed and nothing filed: {calls:?}"
        );

        let (base, log) =
            held_partial_car_stub("changes", "1".repeat(40), Some(failed.clone())).await;
        let prompt = dispatch_held_forced(&base, true)
            .await
            .expect("forced past an unread partial listing")
            .prompt;
        assert!(!prompt.contains("== REPAIR"), "{prompt}");
        let calls = log.calls.lock().unwrap().clone();
        assert!(
            calls
                .iter()
                .any(|(m, p, _)| m == "POST" && p == "/api/jobs"),
            "the run is filed: {calls:?}"
        );

        let (base, _) = held_partial_car_stub("changes", "1".repeat(40), Some(failed)).await;
        let http = crate::sor_client::machine_client().unwrap();
        let fetch = |path: String| {
            let (http, base) = (&http, base.as_str());
            async move { crate::sor_client::api_at(http, base, reqwest::Method::GET, &path, None).await }
        };
        let said = crate::brief::repair_for(&json!({ "id": PACKET }), &fetch, |_| {
            bail!("unread listing needs no forge")
        })
        .await
        .expect_err("the brief says what it could not judge");
        assert!(said.contains("open partial cars"), "{said}");
    }

    /// THE PARTIAL LISTING IS PAGED (review 2170bf0a B1): one `limit=50`
    /// page is not the item's open partial cars once there are more, and
    /// the car owed the repair may be the 51st. Here the first page holds
    /// fifty landed pieces — open, merged, nothing to judge — and the car
    /// in flight is on page two, where it is reached and judged.
    #[tokio::test]
    async fn the_open_partial_cars_are_read_past_one_page() {
        let landed: Vec<Value> = (0..50)
            .map(|i| {
                json!({ "id": format!("landed-{i}"), "status": "open",
                        "metadata": { "partial_item": PACKET, "branch": format!("feat/piece-{i}"),
                                      "merged": "true", "merge_ref": "60d95aadf8bb" } })
            })
            .collect();
        let tail = json!({ "id": HELD_CAR, "status": "open",
                           "metadata": { "partial_item": PACKET, "branch": "feat/the-tail" } });
        let pages = std::sync::Mutex::new(Vec::new());
        let read = read_item_cars(
            PACKET,
            |path: String| {
                let (landed, tail) = (landed.clone(), tail.clone());
                if path.contains("%22partial_item%22") {
                    pages.lock().unwrap().push(path.clone());
                }
                async move {
                    if path.contains("%22partial_item%22") {
                        let page = if path.ends_with("&offset=0") {
                            landed
                        } else {
                            assert!(path.ends_with("&offset=50"), "{path}");
                            vec![tail]
                        };
                        return Ok(Some(json!({ "data": page, "total": 51 })));
                    }
                    if path == format!("/api/jobs/{HELD_CAR}") {
                        anyhow::bail!("the tail car could not be read");
                    }
                    Ok(Some(json!({ "data": [], "total": 0 })))
                }
            },
            |_| bail!("unread car needs no forge"),
        )
        .await
        .expect("read");
        assert!(read.unread_partials.is_none(), "{:?}", read.unread_partials);
        let (car, judged) = read.in_flight.expect("the car on page two is judged");
        assert_eq!(car["id"], json!(HELD_CAR));
        assert!(matches!(judged, RepairRead::Unread(_)), "{judged:?}");
        assert_eq!(pages.lock().unwrap().len(), 2, "two pages of the listing");
    }

    /// ONLY A REVIEW'S OR THE DOCK'S RETURN IS A PARTIAL CAR'S REPAIR
    /// (review 2170bf0a N1). An UNFINISHED partial car — one `boss car
    /// open --partial-item` opened, whose building run has closed — reads
    /// as owed a `build` repair, and the in-flight door would tell the
    /// next builder to adopt its branch. Although `build_packet` now lets
    /// `--started` retain that partial provenance, selection stays limited
    /// to a review or dock return: an unfinished piece alone is not an
    /// instruction to choose it as the item's next build. `prior_work`
    /// still prints the open piece.
    #[tokio::test]
    async fn an_unfinished_partial_car_is_not_briefed_as_a_repair() {
        let unfinished = json!({ "id": HELD_CAR, "status": "open",
            "metadata": { "partial_item": PACKET, "branch": "feat/unfinished-piece",
                          "agent_run": RUN },
            "steps": [{ "spec_slug": "gate", "status": "pending", "metadata": {} }] });
        assert!(
            unfinished_repair(&unfinished).is_some(),
            "the fixture is an unfinished car"
        );
        let read = read_item_cars(
            PACKET,
            |path: String| {
                let car = unfinished.clone();
                async move {
                    Ok(Some(if path.contains("%22partial_item%22") {
                        json!({ "data": [car], "total": 1 })
                    } else if path == format!("/api/jobs/{HELD_CAR}") {
                        car
                    } else if path == format!("/api/jobs/{RUN}") {
                        json!({ "id": RUN, "kind": "agent-run", "status": "closed" })
                    } else {
                        json!({ "data": [], "total": 0 })
                    }))
                }
            },
            |_| bail!("unfinished car needs no forge"),
        )
        .await
        .expect("read");
        assert!(read.in_flight.is_none(), "{:?}", read.in_flight);
        assert!(read.unread_partials.is_none(), "{:?}", read.unread_partials);
    }

    async fn dispatch_held(base: &str) -> Result<Dispatched> {
        dispatch_held_forced(base, false).await
    }

    async fn dispatch_held_forced(base: &str, force: bool) -> Result<Dispatched> {
        dispatch_to_with_content(
            &crate::sor_client::machine_client().unwrap(),
            base,
            &repo(),
            PACKET,
            Some("build"),
            None,
            &Overrides::default(),
            force,
            None,
            "claude@algedonic.dev",
            "emp-david",
            "h",
            BriefSource::Rendered,
            None,
            None,
            |_| Ok("1".repeat(40)),
        )
        .await
    }

    /// THE REPAIR ROAD (backlog 99b7ae76). Measured 2026-10-16: car
    /// ff1b7a35 stood held, review run fae63341 recorded `changes` at its
    /// head, and `boss dispatch 62ebae10` refused with "let that car
    /// land" — leaving `--force`, which also skips the duplicate guard.
    /// Now the dispatch is ADMITTED, without `--force`, as a repair of
    /// that car: the brief names the car, its branch, the head the review
    /// read, the review run and its findings verbatim, and the run packet
    /// records which car it repairs. Both reads happen before the claim.
    #[tokio::test]
    async fn a_car_whose_review_asked_for_changes_is_dispatched_as_its_repair() {
        let (base, log) = held_car_stub("changes", "1".repeat(40)).await;
        let prompt = dispatch_held(&base)
            .await
            .expect("a changes verdict at the car's head is a repair, not a duplicate")
            .prompt;

        let repair = prompt.find("== REPAIR").expect("the repair section");
        let packet = prompt.find("== THE PACKET").expect("the packet");
        let invariants = prompt.find("== THE INVARIANTS").expect("the invariants");
        assert!(packet < repair && repair < invariants, "{prompt}");
        for want in [
            HELD_CAR,
            "fix/dispatch-launch-bases-the-worktree-on-fetched-origin-main",
            &"1".repeat(40),
            CAR_REVIEWER,
            "B1 (blocking): the private ref lock races a concurrent fetch.",
            "--hold",
        ] {
            assert!(prompt.contains(want), "{want:?} in the brief:\n{prompt}");
        }

        let calls = log.calls.lock().unwrap().clone();
        let at = |p: &str| {
            calls
                .iter()
                .position(|(m, path, _)| m == "GET" && path == p)
                .unwrap_or_else(|| panic!("{p} read: {calls:?}"))
        };
        let claim = calls
            .iter()
            .position(|(_, p, _)| p.ends_with("/claim"))
            .expect("claimed");
        assert!(at(&format!("/api/jobs/{HELD_CAR}")) < claim, "{calls:?}");
        assert!(
            at(&format!("/api/jobs/{CAR_REVIEWER}")) < claim,
            "{calls:?}"
        );
        let filed = calls
            .iter()
            .find(|(m, p, _)| m == "POST" && p == "/api/jobs")
            .map(|(_, _, b)| b.clone())
            .expect("the run is filed");
        assert_eq!(
            filed["metadata"]["repair"],
            json!({
                "car": HELD_CAR,
                "branch": "fix/dispatch-launch-bases-the-worktree-on-fetched-origin-main",
                "head": "1".repeat(40),
                "continuation_head": "1".repeat(40),
                "review": CAR_REVIEWER,
            })
        );
    }

    /// …and only then. A held car whose review RELEASED it, or asked for
    /// changes of an older head (the repair is in; it owes a review), is
    /// still the in-flight door's refusal — now saying why it is not a
    /// repair — and nothing is claimed or filed.
    #[tokio::test]
    async fn a_car_not_owed_a_repair_is_still_refused_saying_why() {
        for (verdict, reviewed, why) in [
            ("release", "1".repeat(40), "\"release\""),
            ("changes", "2".repeat(40), "22222222"),
        ] {
            let (base, log) = held_car_stub(verdict, reviewed).await;
            let err = dispatch_held(&base).await.expect_err("refused");
            let text = format!("{err:#}");
            assert!(text.contains("ALREADY A CAR"), "{text}");
            assert!(text.contains("not a repair"), "{text}");
            assert!(text.contains(why), "{why:?} in {text}");
            let calls = log.calls.lock().unwrap().clone();
            assert!(
                !calls
                    .iter()
                    .any(|(m, p, _)| p.ends_with("/claim") || (m == "POST" && p == "/api/jobs")),
                "nothing claimed and nothing filed: {calls:?}"
            );
        }
    }

    /// The forge reader for a repair read that must judge without the
    /// forge: an unfinished build, a released car, a dock red. Reaching
    /// it is an `Unread`, which every assertion below would see.
    fn no_forge(reference: &str) -> Result<String> {
        bail!("{reference}: this repair read must be judged without the forge")
    }

    #[tokio::test]
    async fn a_car_at_build_or_a_red_gate_is_a_repair_before_review() {
        for (state, metadata) in [
            ("pending", json!({})),
            (
                "ready",
                json!({"gate_run": "gate-red", "gated_head": "abc1234",
                "last_verdict": {"gate_run": "gate-red", "verdict": "failed"}}),
            ),
        ] {
            let car = json!({"id": HELD_CAR, "kind": "ship-a-change", "status": "open",
            "metadata": {"backlog_item": PACKET, "branch": "fix/unfinished", "agent_run": RUN},
            "steps": [
                {"spec_slug": "build", "status": "active"},
                {"spec_slug": "gate", "status": state, "metadata": metadata},
                {"spec_slug": "review", "status": "pending", "metadata": {}}
            ]});
            let read = read_repair(
                HELD_CAR,
                |path| {
                    let car = car.clone();
                    async move {
                        if path == format!("/api/jobs/{HELD_CAR}") {
                            Ok(Some(car))
                        } else {
                            assert_eq!(path, format!("/api/jobs/{RUN}"));
                            Ok(Some(
                                json!({"id": RUN, "kind": "agent-run", "status": "closed"}),
                            ))
                        }
                    }
                },
                no_forge,
            )
            .await;
            let (repair, _) = in_flight_door(PACKET, Some((car, read)), false)
                .expect("an unfinished car is a repair target without --force");
            let repair = repair.expect("the builder must receive the existing branch");
            assert_eq!(repair.car, HELD_CAR);
            assert_eq!(repair.branch, "fix/unfinished");
            assert!(!repair_section(&repair).contains("came back from review with CHANGES"));
        }
    }

    /// EVERY REPAIR ADOPTS ITS CAR THROUGH A TRACKING BRANCH, THEN TAKES
    /// THE RECEIPT (backlog 47f42c1a, 49a64236, 69af68dd, e35404e4).
    /// Measured on 2026-11-18 across five repair runs: the car's branch was
    /// still checked out in an earlier builder's worktree, so the section's
    /// `checkout -b <branch> origin/<branch>` failed and each builder
    /// improvised a local name tracking the forge branch — the shape
    /// `worktree_tracked_car_branch` already keys the car on (d5bebca7).
    /// And a receipt taken before that checkout bound the worker to
    /// origin/main, which the car never descends from. All three origins'
    /// sections print the one command, the push to the car branch, and the
    /// receipt AFTER the checkout; the unfinished-car one printed none.
    #[test]
    fn every_repair_section_adopts_the_car_through_a_tracking_branch_before_the_receipt() {
        let branch = "fix/held-by-a-dead-worktree";
        for origin in [
            RepairOrigin::Review,
            RepairOrigin::Build,
            RepairOrigin::ReturnedGate,
            RepairOrigin::DockRed,
        ] {
            let repair = Repair {
                origin: origin.clone(),
                car: HELD_CAR.into(),
                branch: branch.into(),
                head: "abc1234".into(),
                continuation_head: None,
                review: "review-run".into(),
                gate_run: "gate-red".into(),
                findings: "the findings".into(),
            };
            let section = repair_section(&repair);
            if origin == RepairOrigin::Review {
                assert!(
                    repair.record().get("continuation_head").is_none(),
                    "legacy shape"
                );
                assert!(
                    section.contains("continuation head: unobserved"),
                    "{section}"
                );
                assert!(
                    !section.contains("independently observed and rechecked"),
                    "{section}"
                );
                assert!(
                    section.contains("fresh dispatch before checkout"),
                    "{section}"
                );
            }
            let adopt = format!(
                "`git -C <your worktree> checkout -b repair/{}-<run8> --track origin/{branch}`",
                &HELD_CAR[..8]
            );
            let at = section
                .find(&adopt)
                .unwrap_or_else(|| panic!("{}: must print {adopt}: {section}", origin.as_str()));
            let receipt = section.find("--started").unwrap_or_else(|| {
                panic!(
                    "{}: must say when the receipt runs: {section}",
                    origin.as_str()
                )
            });
            assert!(
                receipt > at,
                "{}: the receipt must come after the checkout: {section}",
                origin.as_str()
            );
            for want in [
                format!("`git -C <your worktree> push origin HEAD:{branch}`"),
                "fast-forward".to_string(),
                "amend".to_string(),
            ] {
                assert!(
                    section.contains(&want),
                    "{}: {want}: {section}",
                    origin.as_str()
                );
            }
            assert!(
                !section.contains(&format!("checkout -b {branch} origin/{branch}")),
                "{}: the car's own name is held by an earlier worktree: {section}",
                origin.as_str()
            );
        }
    }

    /// A HAND-HELD CAR WHOSE REVIEW ASKED FOR CHANGES IS OWED A REPAIR
    /// (backlog 6b7ce015). Measured 2026-11-17 on car fdbe18aa: `boss hold`
    /// placed a person's hold at 03:14Z on a car that carried none, review
    /// run d1581351 recorded CHANGES at the car's gated head 1540aaf4, and
    /// `boss dispatch 82007279` refused the repair ("ALREADY A CAR") because
    /// the hold recorded no `hold_sha` — leaving `--force` as the only road.
    ///
    /// The whole route, through the writer `boss hold` itself uses
    /// (`steps::hold_patch`): hold, then a reviewer on the step, then
    /// CHANGES at the head the car's green vouches for, then the dispatch
    /// is admitted as that car's REPAIR. The hold stays bound to no head —
    /// a person's hold is never a reviewer's to release
    /// (`car::hold_as_judged`) — so the repair door reads the head the
    /// car's green vouches for, the head the decided-review door reads too
    /// (`review_head`). Its continuation still needs an observed forge head.
    /// Only a car whose green names another head, or that has none, is
    /// judged against the twice-read forge head (backlog 8bd1bcf5; review
    /// d109ceeb N-B1 measured the car's first cut dropping the green and
    /// leaving the two doors pointing at each other).
    #[tokio::test]
    async fn a_hand_held_car_whose_review_asked_for_changes_is_a_repair_without_force() {
        let (h1, h2) = ("1".repeat(40), "2".repeat(40));
        let receipt = |head: &str| {
            json!({ "verdict": "green", "head": head, "mode": "full", "fails": [] }).to_string()
        };
        let car = |gate_md: Value| {
            let mut car = json!({"id": HELD_CAR, "kind": "ship-a-change", "status": "open",
            "metadata": {"backlog_item": PACKET, "branch": "fix/hand-held", "agent_run": RUN},
            "steps": [
                {"spec_slug": "gate", "status": "completed", "metadata": gate_md},
                {"id": "car-review", "spec_slug": "review", "title": boss_jobs::car::REVIEW,
                 "status": "active", "metadata": {}}
            ]});
            // `boss hold <car> --reason …`: the merge door body it sends.
            let body = crate::steps::hold_patch(&car["steps"][1]["metadata"], "a person's hold");
            assert!(
                body.get(boss_jobs::car::HOLD_SHA).is_none(),
                "a hand hold is bound to no head: {body}"
            );
            for (k, v) in body.as_object().unwrap() {
                car["steps"][1]["metadata"][k] = v.clone();
            }
            // `boss dispatch <car> --step review` names its reviewer.
            car["steps"][1]["metadata"]["agent_run"] = json!(CAR_REVIEWER);
            car
        };
        let changes_at = |car: &Value, head: &str| {
            json!({"id": CAR_REVIEWER, "kind": "agent-run", "status": "closed",
                "opened_at": "2026-11-17T14:00:00Z",
                "metadata": {"packet": HELD_CAR, "step": boss_jobs::car::REVIEW_SLUG,
                    "review": crate::review_verdict::review_record(
                        car, head, "changes", "B1: dates the wait from the wrong instant", "t")}})
        };
        let read = |car: Value, reviewer: Value, forge_head: Option<String>| async move {
            let fetched = car.clone();
            let read = read_repair(
                HELD_CAR,
                move |path| {
                    let (car, reviewer) = (fetched.clone(), reviewer.clone());
                    async move {
                        if path == format!("/api/jobs/{HELD_CAR}") {
                            Ok(Some(car))
                        } else if path == review_runs_query(HELD_CAR) {
                            Ok(Some(json!({"data": [reviewer], "total": 1})))
                        } else {
                            assert_eq!(path, format!("/api/jobs/{CAR_REVIEWER}"));
                            Ok(Some(reviewer))
                        }
                    }
                },
                |_| forge_head.clone().context("fixture forge unread"),
            )
            .await;
            in_flight_door(PACKET, Some((car, read)), false)
        };

        // The measured case: CHANGES at the gated head — a REPAIR, unforced,
        // and judged at H1, as main's 6b7ce015 judged it, continuing H2.
        let held = car(json!({"gated_head": h1, "receipt": receipt(&h1)}));
        let (repair, said) = read(held.clone(), changes_at(&held, &h1), Some(h2.clone()))
            .await
            .expect("a CHANGES verdict on a hand-held car is its repair, without --force");
        let repair = repair.expect("the builder receives the car's own branch");
        assert_eq!(repair.origin, RepairOrigin::Review);
        assert_eq!(repair.car, HELD_CAR);
        assert_eq!(repair.branch, "fix/hand-held");
        assert_eq!(repair.head, h1);
        assert_eq!(repair.review, CAR_REVIEWER);
        assert!(said.unwrap_or_default().contains("REPAIR"));

        // A newer green (the repair re-gated) is in: CHANGES of the older
        // head owes a review of the new one, not another build.
        let mut repaired = held.clone();
        repaired["metadata"]["regate_receipt"] = json!(receipt(&h2));
        let why = read(repaired, changes_at(&held, &h1), Some(h2.clone()))
            .await
            .expect_err("the repair is in");
        assert!(why.contains("22222222"), "names the green's head: {why}");
        assert!(
            why.contains("--step review"),
            "names the owed review: {why}"
        );

        // A car no green vouches for (the ungated cars main could not
        // serve) is judged against the independently observed forge head.
        let ungated = car(json!({}));
        assert!(
            read(ungated.clone(), changes_at(&ungated, &h1), Some(h1.clone()))
                .await
                .is_ok()
        );
        let why = read(ungated.clone(), changes_at(&ungated, &h1), None)
            .await
            .expect_err("no observed forge head to judge at");
        assert!(why.contains("fixture forge unread"), "{why}");
    }

    /// ONE HEAD READING FOR BOTH DOORS ON AN UNBOUND CAR (review d109ceeb
    /// N-B1, backlog 8bd1bcf5). A car STOPped by `boss hold` with no
    /// review binding, CHANGES at its gated head H1; the repair run
    /// published H2 to the forge, as every gate requires, and its gate went
    /// red, so no green reached the car and its receipt still names H1.
    /// The car's first cut judged the repair door at the forge (H2: "owes a
    /// review of that head") and the decided-review door at the receipt
    /// (H1: "decided, dispatch the repair"), so each pointed at the other
    /// and only `--force` passed. Ported from the reviewer's probe: the
    /// whole sequence, through both doors, at each turn.
    #[tokio::test]
    async fn an_unbound_repair_after_a_red_attempt_reads_one_head_through_both_doors() {
        let (h1, h2) = ("1".repeat(40), "2".repeat(40));
        let receipt = |head: &str| {
            json!({ "verdict": "green", "head": head, "mode": "full", "fails": [] }).to_string()
        };
        let mut car = json!({"id": HELD_CAR, "kind": "ship-a-change", "status": "open",
        "metadata": {"backlog_item": PACKET, "branch": "fix/hand-held", "agent_run": RUN},
        "steps": [
            {"spec_slug": "gate", "status": "completed",
             "metadata": {"gated_head": h1, "receipt": receipt(&h1)}},
            {"id": "car-review", "spec_slug": "review", "title": boss_jobs::car::REVIEW,
             "status": "active", "metadata": {}}
        ]});
        let body = crate::steps::hold_patch(&car["steps"][1]["metadata"], "a person's hold");
        for (k, v) in body.as_object().unwrap() {
            car["steps"][1]["metadata"][k] = v.clone();
        }
        car["steps"][1]["metadata"][boss_jobs::car::OPERATOR_STOP] = json!(true);
        car["steps"][1]["metadata"]["agent_run"] = json!(CAR_REVIEWER);
        assert!(boss_jobs::car_release::hold_sha(&car).is_none(), "unbound");
        let reviewer = json!({"id": CAR_REVIEWER, "kind": "agent-run", "status": "closed",
            "opened_at": "2026-11-17T14:00:00Z",
            "metadata": {"packet": HELD_CAR, "step": boss_jobs::car::REVIEW_SLUG,
                "review": crate::review_verdict::review_record(
                    &car, &h1, "changes", "B1: probe", "t")}});
        let repair_door = |car: Value, forge_head: String| {
            let (fetched, rv) = (car.clone(), reviewer.clone());
            async move {
                read_repair(
                    HELD_CAR,
                    move |path| {
                        let (car, reviewer) = (fetched.clone(), rv.clone());
                        async move {
                            if path == format!("/api/jobs/{HELD_CAR}") {
                                Ok(Some(car))
                            } else if path == review_runs_query(HELD_CAR) {
                                Ok(Some(json!({"data": [reviewer], "total": 1})))
                            } else {
                                Ok(Some(reviewer))
                            }
                        }
                    },
                    move |_| Ok(forge_head.clone()),
                )
                .await
            }
        };

        // The red attempt: forge at H2, the car's green still at H1. The
        // decided-review door refuses the review and names the repair, so
        // the repair door must admit it — at H1, the head both doors read.
        let decided = review_already_decided(&car, &reviewer).expect("decided at H1");
        assert_eq!(
            (decided.head.as_str(), decided.verdict.as_str()),
            (h1.as_str(), "changes")
        );
        let read = repair_door(car.clone(), h2.clone()).await;
        let RepairRead::Owed(repair) = &read else {
            panic!("the repair the decided-review door points at is admitted: {read:?}");
        };
        assert_eq!(repair.head, h1);
        let section = repair_section(repair);
        assert_eq!(repair.record()["head"], h1);
        assert_eq!(repair.record()["continuation_head"], h2);
        assert!(
            section.contains(&format!("judgement head: {h1}")),
            "{section}"
        );
        assert!(
            section.contains("confirm its head is the continuation head"),
            "{section}"
        );
        assert!(
            section.contains("--started rechecks that continuation"),
            "{section}"
        );
        assert!(
            section.contains("push origin HEAD:fix/hand-held"),
            "{section}"
        );
        assert!(
            section.contains(&format!("continuation head: {h2}")),
            "the admitted repair must continue the failed H2 work: {section}"
        );
        let (repair, _) = in_flight_door(PACKET, Some((car.clone(), read)), false)
            .expect("no --force: the repair door admits it");
        assert_eq!(repair.expect("the car's own branch").car, HELD_CAR);

        // The repair goes green at H2: the repair door owes a review of
        // H2, and the decided-review door admits that review.
        let mut repaired = car.clone();
        repaired["metadata"]["regate_receipt"] = json!(receipt(&h2));
        let read = repair_door(repaired.clone(), h2.clone()).await;
        let RepairRead::NotOwed(why) = &read else {
            panic!("the repair is in: {read:?}");
        };
        assert!(
            why.contains("--step review"),
            "names the owed review: {why}"
        );
        assert_eq!(
            review_already_decided(&repaired, &reviewer),
            None,
            "the review the repair door names is admitted"
        );
    }

    /// A MALFORMED `reviewed_sha` IS NAMED AS ONE (review d109ceeb N2). The
    /// first cut validated the verdict by judging it at its own
    /// `reviewed_sha`, so a malformed one read "no readable current forge
    /// head" — a fault of the forge it never read.
    #[tokio::test]
    async fn a_malformed_reviewed_sha_is_not_read_as_an_unread_forge() {
        let h1 = "1".repeat(40);
        let receipt =
            json!({ "verdict": "green", "head": h1, "mode": "full", "fails": [] }).to_string();
        let car = json!({"id": HELD_CAR, "kind": "ship-a-change", "status": "open",
        "metadata": {"backlog_item": PACKET, "branch": "fix/hand-held", "agent_run": RUN},
        "steps": [
            {"spec_slug": "gate", "status": "completed",
             "metadata": {"gated_head": h1, "receipt": receipt}},
            {"id": "car-review", "spec_slug": "review", "title": boss_jobs::car::REVIEW,
             "status": "active", "metadata": {"hold": "a person's hold",
                                              "agent_run": CAR_REVIEWER}}
        ]});
        let mut reviewer = json!({"id": CAR_REVIEWER, "kind": "agent-run", "status": "closed",
            "opened_at": "2026-11-17T14:00:00Z",
            "metadata": {"packet": HELD_CAR, "step": boss_jobs::car::REVIEW_SLUG,
                "review": crate::review_verdict::review_record(
                    &car, &h1, "changes", "B1: probe", "t")}});
        reviewer["metadata"]["review"]["reviewed_sha"] = json!("not-a-sha");
        let rv = reviewer.clone();
        let fetched = car.clone();
        let read = read_repair(
            HELD_CAR,
            move |path| {
                let (car, reviewer) = (fetched.clone(), rv.clone());
                async move {
                    if path == format!("/api/jobs/{HELD_CAR}") {
                        Ok(Some(car))
                    } else if path == review_runs_query(HELD_CAR) {
                        Ok(Some(json!({"data": [reviewer], "total": 1})))
                    } else {
                        Ok(Some(reviewer))
                    }
                }
            },
            |_| panic!("a malformed verdict is refused before the forge is read"),
        )
        .await;
        let RepairRead::NotOwed(why) = &read else {
            panic!("a malformed verdict owes nothing: {read:?}");
        };
        assert!(why.contains("malformed reviewed_sha"), "{why}");
        assert!(!why.contains("forge"), "{why}");
    }

    /// A FREED REVIEW CLAIM KEEPS ITS VERDICT READABLE (backlog 091ed832).
    /// Measured 2026-11-19 on car 5b6ed675: re-review d109ceeb recorded
    /// CHANGES at 140b28d4, the conductor ran `boss step release` on the
    /// finished claim, and `boss dispatch 8bd1bcf5` refused the repair with
    /// "no reviewer has been dispatched to car 5b6ed675's review step yet";
    /// on car 5a1cbc09 the same release (run 75a760c9) left item 47601829
    /// briefed as a FRESH BUILD. The release patch nulls the step's
    /// `agent_run` on purpose (the run's delivery follows that edge) and
    /// keeps the run as `released.from_run`, so the doors read it there.
    /// Driven through the writer `boss step release` itself sends
    /// (`steps::release_patch`), so the fixture is the shape on the record.
    #[tokio::test]
    async fn a_released_review_claim_still_owes_its_changes_repair() {
        let h1 = "1".repeat(40);
        let mut car = json!({"id": HELD_CAR, "kind": "ship-a-change", "status": "open",
        "metadata": {boss_jobs::car::PARTIAL_ITEM: PACKET, "branch": "fix/released-review",
                     "agent_run": RUN},
        "steps": [
            {"spec_slug": "gate", "status": "completed",
             "metadata": {"gated_head": h1}},
            {"id": "car-review", "spec_slug": "review", "title": boss_jobs::car::REVIEW,
             "status": "active", "assignee_id": "agent-codex",
             "metadata": {"hold": "trust-boundary car", "hold_sha": h1,
                          "agent_run": CAR_REVIEWER}}
        ]});
        let changes = json!({"id": CAR_REVIEWER, "kind": "agent-run", "status": "closed",
            "opened_at": "2026-11-19T09:40:00Z",
            "metadata": {"packet": HELD_CAR, "step": boss_jobs::car::REVIEW_SLUG,
                "review": crate::review_verdict::review_record(
                    &car, &h1, "changes", "B1: the head is read off the wrong ref", "t")}});
        let patch = crate::steps::release_patch(
            &car["steps"][1],
            "the review is recorded; freeing the claim for the re-review",
            Some("agent-claude"),
            "2026-11-19T09:52:39Z",
        );
        for (k, v) in patch.as_object().unwrap() {
            car["steps"][1]["metadata"][k] = v.clone();
        }
        car["steps"][1]["status"] = json!("ready");
        car["steps"][1]["assignee_id"] = Value::Null;
        assert_eq!(
            car["steps"][1]["metadata"]["agent_run"],
            Value::Null,
            "the release still frees the claim's edge"
        );

        // The pure doors: the repair is owed, and the head is decided.
        assert_eq!(
            repair_owed(&car, &changes).map(|r| r.review),
            Ok(CAR_REVIEWER.to_string())
        );
        assert_eq!(
            review_already_decided(&car, &changes).map(|d| d.verdict),
            Some("changes".to_string()),
            "the decided-review door reads the released run"
        );

        // Through the reads the dispatch makes, for a closing car and for
        // a partial one (the 5a1cbc09 case).
        let listing = format!("{}&offset=0", open_partial_cars_query(PACKET));
        let fetch = |path: String| {
            let (car, changes, listing) = (car.clone(), changes.clone(), listing.clone());
            async move {
                if path == format!("/api/jobs/{HELD_CAR}") {
                    Ok(Some(car))
                } else if path == review_runs_query(HELD_CAR) {
                    Ok(Some(json!({"data": [changes], "total": 1})))
                } else if path == listing {
                    Ok(Some(json!({"data": [car], "total": 1})))
                } else {
                    assert_eq!(path, format!("/api/jobs/{CAR_REVIEWER}"));
                    Ok(Some(changes))
                }
            }
        };
        // A bound car is judged at its binding; its continuation is observed separately.
        let forge = |_: &str| Ok("2".repeat(40));
        match read_repair(HELD_CAR, &fetch, forge).await {
            RepairRead::Owed(r) => {
                assert_eq!(r.origin, RepairOrigin::Review);
                assert_eq!(r.review, CAR_REVIEWER);
                assert_eq!(r.head, h1);
                assert_eq!(r.continuation_head, Some("2".repeat(40)));
            }
            other => panic!("a released claim's CHANGES is still owed its repair: {other:?}"),
        }
        match partial_repair(PACKET, &fetch, &forge).await {
            Ok(Some((owed, RepairRead::Owed(r)))) => {
                assert_eq!(owed["id"], json!(HELD_CAR));
                assert_eq!(r.review, CAR_REVIEWER);
            }
            other => panic!("the partial car is the item's repair, not a fresh build: {other:?}"),
        }

        // CONTROL: a step that names no run, now or released, still reads
        // as no reviewer — the fallback is the release record, nothing else.
        let mut never = car.clone();
        never["steps"][1]["metadata"]
            .as_object_mut()
            .unwrap()
            .remove(boss_jobs::step_release::KEY);
        let why = repair_owed(&never, &changes).expect_err("no reviewer named");
        assert!(why.contains("no reviewer"), "{why}");
    }

    /// A RELEASED CAR THE DOCK GARAGED RED IS OWED A REPAIR (backlog
    /// f76b7661). Measured 2026-11-11: car 4b740c44 was released on review
    /// e55ae009, then its dock re-gate went red twice at head cd42d891 on
    /// a real interaction with a test on main, and the dock garaged it —
    /// its own judgement that the red stands at this head, whose sentence
    /// tells the BUILDER to repair it. `boss dispatch d0cf2cdc` refused
    /// ("the dock boards the car on that release and no repair is owed"),
    /// offering only --force, while the dock refused to board it: the two
    /// halves disagreed. The release still frees the car from its REVIEW;
    /// the garaged red is a second, later fact, and it is the one that
    /// owes the build. A red the dock still retries stays the refusal,
    /// naming that retry, and so does a red of a head the dock is no
    /// longer judging.
    #[tokio::test]
    async fn a_released_car_the_dock_garaged_red_is_a_repair_without_force() {
        const GATE_RUN: &str = "4d77c25e-0b1e-4c1a-9d0e-5a1b2c3d4e5f";
        let (hold, head, main) = ("b".repeat(40), "c".repeat(40), "f".repeat(40));
        let car = |garaged: bool, stamped: &str| {
            let car = json!({"id": HELD_CAR, "kind": "ship-a-change", "status": "open",
            "metadata": {"backlog_item": PACKET, "branch": "fix/released-then-red",
                "agent_run": RUN,
                boss_jobs::dock_red::BASE_REGATE: {
                    "main": main, "head": stamped, "gate_run": GATE_RUN,
                    boss_jobs::dock_red::RED: {"gate_run": GATE_RUN, "head": head,
                        "main": main, "verdict": "failed", "checks": ["test"],
                        "garaged": garaged}}},
            "steps": [
                {"spec_slug": "gate", "status": "completed", "metadata": {}},
                {"spec_slug": "review", "status": "active", "metadata": {
                    "hold": null, "hold_sha": hold, "agent_run": CAR_REVIEWER,
                    boss_jobs::car::RELEASE: {"sha": hold, "review": CAR_REVIEWER,
                        "verdict": "release"}}}
            ]});
            let reviewer = json!({"id": CAR_REVIEWER, "kind": "agent-run", "status": "closed",
                "opened_at": "2026-11-11T05:30:00Z",
                "metadata": {"packet": HELD_CAR, "step": boss_jobs::car::REVIEW_SLUG,
                    "review": crate::review_verdict::review_record(
                        &car, &hold, "release", "no findings", "t")}});
            (car, reviewer)
        };
        let read = |car: Value, reviewer: Value| async move {
            let fetched = car.clone();
            let read = read_repair(
                HELD_CAR,
                move |path| {
                    let (car, reviewer) = (fetched.clone(), reviewer.clone());
                    async move {
                        if path == format!("/api/jobs/{HELD_CAR}") {
                            Ok(Some(car))
                        } else if path == review_runs_query(HELD_CAR) {
                            Ok(Some(json!({"data": [reviewer], "total": 1})))
                        } else {
                            assert_eq!(path, format!("/api/jobs/{CAR_REVIEWER}"));
                            Ok(Some(reviewer))
                        }
                    }
                },
                no_forge,
            )
            .await;
            in_flight_door(PACKET, Some((car, read)), false)
        };

        // Garaged at the head the dock is judging: a repair, unforced.
        let (garaged, reviewer) = car(true, &head);
        let (repair, said) = read(garaged, reviewer)
            .await
            .expect("a garaged dock red is a repair target without --force");
        let repair = repair.expect("the builder must receive the car's branch");
        assert_eq!(repair.origin, RepairOrigin::DockRed);
        assert_eq!(repair.car, HELD_CAR);
        assert_eq!(repair.branch, "fix/released-then-red");
        assert_eq!(repair.head, head, "the head the red judged");
        assert_eq!(repair.gate_run, GATE_RUN);
        for want in [GATE_RUN, "failed", "test", "ffffffff"] {
            assert!(
                repair.findings.contains(want),
                "{want}: {}",
                repair.findings
            );
        }
        assert_eq!(
            repair.record(),
            json!({"car": HELD_CAR, "branch": "fix/released-then-red", "head": head,
                   "origin": "dock-red", "gate_run": GATE_RUN})
        );
        let said = said.expect("the door says what it admitted");
        assert!(
            said.contains("4d77c25e") && said.contains("garaged"),
            "{said}"
        );
        let section = repair_section(&repair);
        for want in [GATE_RUN, "--rebase", "--park-", "fix/released-then-red"] {
            assert!(section.contains(want), "{want}: {section}");
        }
        assert!(
            !section.contains("came back from review with CHANGES"),
            "{section}"
        );
        assert!(!section.contains("unfinished"), "{section}");

        // A red the dock still retries is not yet the builder's: refused,
        // naming the release AND the retry.
        let (retried, reviewer) = car(false, &head);
        let why = read(retried, reviewer).await.expect_err("refused");
        assert!(why.contains("not a repair"), "{why}");
        assert!(why.contains("carries no hold"), "{why}");
        assert!(why.contains("re-gates it again"), "{why}");

        // A red of a head the dock has since replayed past: its new
        // re-gate is in flight, so nothing is owed yet.
        let (moved, reviewer) = car(true, &"d".repeat(40));
        let why = read(moved, reviewer).await.expect_err("refused");
        assert!(why.contains("not a repair"), "{why}");
        assert!(why.contains("dddddddd"), "{why}");
    }

    /// BACKLOG 09530543, finish line (2). Car de92ef9b conflicted with main
    /// on StationPage.svelte, and the repair door answered "ALREADY A CAR
    /// ... not ready for another build" until a re-gate the replay could
    /// never produce garaged it. Both halves are driven here: the stamp is
    /// the one the dock's walk writes on a conflicting replay
    /// (`RegateStamp::with_refused_replay` over git's `ReplayConflict`),
    /// and the in-flight door admits the car's repair UNFORCED while both
    /// forge refs still stand at the heads git witnessed. A branch or main
    /// that moved since is the dock's to replay again, and a forge that
    /// cannot be read judged nothing.
    #[tokio::test]
    async fn a_parked_car_whose_dock_replay_conflicts_is_a_repair_without_force() {
        use crate::train::dock_regate::{BASE_REGATE, RegateStamp};
        const BRANCH: &str = "fix/replay-conflict";
        let (main, head) = ("a".repeat(40), "b".repeat(40));
        let refused = anyhow::Error::new(crate::freshness::ReplayConflict::new(
            main.clone(),
            head.clone(),
            "boss gate --rebase: REFUSED — replay hit a conflict in: StationPage.svelte".into(),
        ));
        let stamp = RegateStamp::for_main(&main, &["StationPage.svelte".to_string()])
            .with_refused_replay(&refused)
            .to_value(chrono::Utc::now());
        let car = json!({"id": HELD_CAR, "kind": "ship-a-change", "status": "open",
        "metadata": {"backlog_item": PACKET, "branch": BRANCH, BASE_REGATE: stamp},
        "steps": [
            {"spec_slug": "gate", "status": "completed", "metadata": {
                "receipt": json!({"verdict": "green", "head": head}).to_string()}},
            {"spec_slug": "review", "status": "ready", "metadata": {}}
        ]});
        let read = |forge_main: Option<String>, forge_head: String, force: bool| {
            let car = car.clone();
            async move {
                let fetched = car.clone();
                let read = read_repair(
                    HELD_CAR,
                    move |path| {
                        let car = fetched.clone();
                        async move {
                            assert_eq!(path, format!("/api/jobs/{HELD_CAR}"));
                            Ok(Some(car))
                        }
                    },
                    move |reference: &str| match reference {
                        "refs/heads/main" => forge_main.clone().ok_or_else(|| {
                            anyhow::anyhow!("git ls-remote origin refs/heads/main: down")
                        }),
                        "refs/heads/fix/replay-conflict" => Ok(forge_head.clone()),
                        other => bail!("unexpected ref {other}"),
                    },
                )
                .await;
                in_flight_door(PACKET, Some((car, read)), force)
            }
        };

        // Both refs where git witnessed the conflict: a repair, unforced.
        let (repair, said) = read(Some(main.clone()), head.clone(), false)
            .await
            .expect("a current dock replay conflict is a repair target without --force");
        let repair = repair.expect("the builder must receive the car's branch");
        assert_eq!(repair.origin, RepairOrigin::DockConflict);
        assert_eq!(repair.car, HELD_CAR);
        assert_eq!(repair.branch, BRANCH);
        assert_eq!(repair.head, head, "the head git could not replay");
        for want in ["aaaaaaaa", "bbbbbbbb", "StationPage.svelte"] {
            assert!(
                repair.findings.contains(want),
                "{want}: {}",
                repair.findings
            );
        }
        assert_eq!(
            repair.record(),
            json!({"car": HELD_CAR, "branch": BRANCH, "head": head, "origin": "dock-conflict"})
        );
        let said = said.expect("the door says what it admitted");
        assert!(
            said.contains("ff1b7a35") && said.contains("conflict"),
            "{said}"
        );
        let section = repair_section(&repair);
        for want in ["merge origin/main", "--park-", BRANCH, "bbbbbbbb"] {
            assert!(section.contains(want), "{want}: {section}");
        }
        assert!(!section.contains("went red"), "{section}");

        // The branch moved since the replay: the dock replays it again on
        // its next pass, so nothing is owed yet.
        let why = read(Some(main.clone()), "c".repeat(40), false)
            .await
            .expect_err("a conflict at a head the branch has left is refused");
        assert!(why.contains("not a repair"), "{why}");
        assert!(why.contains("no longer current"), "{why}");

        // Main moved since the replay: the same.
        let why = read(Some("d".repeat(40)), head.clone(), false)
            .await
            .expect_err("a conflict against a main the forge has left is refused");
        assert!(why.contains("no longer current"), "{why}");

        // The forge could not be read: nothing was judged, so unforced it
        // refuses and forced it is SAID, never a repair.
        let why = read(None, head.clone(), false)
            .await
            .expect_err("an unread forge is not a repair");
        assert!(why.contains("refs/heads/main"), "{why}");
        let (repair, said) = read(None, head.clone(), true).await.expect("forced");
        assert_eq!(repair, None);
        assert!(said.is_some_and(|s| s.contains("NOT judged")));
    }

    #[tokio::test]
    async fn an_unfinished_car_waits_for_its_current_build_run_to_end() {
        for lost in [false, true] {
            for adopted in [false, true] {
                for state in ["open", "closed", "unreadable", "missing", "malformed"] {
                    let owner = if adopted { "repair-owner" } else { RUN };
                    let mut gate =
                        json!({"spec_slug": "gate", "status": "pending", "metadata": {}});
                    if lost {
                        gate["status"] = json!("ready");
                        gate["metadata"] = json!({"gate_run": "lost-gate", "last_verdict": {
                            "gate_run": "lost-gate", "verdict": "lost"}});
                    }
                    if adopted {
                        gate["metadata"]["build_run"] = json!(owner);
                    }
                    let car = json!({"id": HELD_CAR, "status": "open",
                        "metadata": {"branch": "fix/unfinished", "agent_run": RUN},
                        "steps": [gate]});
                    let read = read_repair(
                        HELD_CAR,
                        |path| {
                            let car = car.clone();
                            async move {
                                if path == format!("/api/jobs/{HELD_CAR}") {
                                    return Ok(Some(car));
                                }
                                assert_eq!(path, format!("/api/jobs/{owner}"));
                                match state {
                                    "unreadable" => anyhow::bail!("owner read unavailable"),
                                    "missing" => Ok(None),
                                    "malformed" => Ok(Some(json!({"id": owner}))),
                                    _ => Ok(Some(
                                        json!({"id": owner, "kind": "agent-run", "status": state}),
                                    )),
                                }
                            }
                        },
                        no_forge,
                    )
                    .await;
                    match state {
                        "closed" => assert!(matches!(read, RepairRead::Owed(_)), "{read:?}"),
                        "open" => match read {
                            RepairRead::NotOwed(why) => assert!(why.contains(owner), "{why}"),
                            other => panic!("open owner must refuse: {other:?}"),
                        },
                        _ => assert!(matches!(read, RepairRead::Unread(_)), "{read:?}"),
                    }
                }
            }
        }
    }

    #[test]
    fn unfinished_repair_leaves_live_gates_boarded_cars_and_stale_returns_alone() {
        let base = json!({"id": HELD_CAR, "status": "open",
            "metadata": {"branch": "fix/unfinished"},
            "steps": [{"spec_slug": "gate", "status": "ready",
                "metadata": {"gate_run": "gate-new", "last_verdict": {
                    "gate_run": "gate-new", "verdict": "failed"}}}]});
        assert!(unfinished_repair(&base).is_some());
        for change in [
            "active",
            "completed",
            "stale",
            "green",
            "train",
            "closed",
            "unreadable",
        ] {
            let mut car = base.clone();
            match change {
                "active" | "completed" => car["steps"][0]["status"] = json!(change),
                "stale" => {
                    car["steps"][0]["metadata"]["last_verdict"]["gate_run"] = json!("gate-old")
                }
                "green" => car["steps"][0]["metadata"]["last_verdict"]["verdict"] = json!("green"),
                "train" => car["metadata"]["train"] = json!("train-one"),
                "closed" => car["status"] = json!("closed"),
                _ => car["steps"] = json!([]),
            }
            assert!(unfinished_repair(&car).is_none(), "{change}: {car}");
        }
    }

    /// A REVIEW RUN WITH NO VERDICT NEITHER MASKS ONE NOR STANDS IN FOR
    /// ONE (backlog 6ba6bb80). Measured 2026-10-21: car ad9f940a stood
    /// held at 462ff162, review run e207853d had asked for changes AT
    /// that head, and a later review run 5e571078 — opened on the same
    /// step, so the step's `agent_run` now named it — closed `refused`
    /// with no verdict. The dispatch read only the run the step names,
    /// found no verdict, and refused the repair as a duplicate build;
    /// seven held cars were masked that way at once. The newest run that
    /// CARRIES a verdict is the one judged — so the standing `changes` is
    /// a repair, and a `release` recorded after it still frees the car.
    #[tokio::test]
    async fn a_verdictless_review_run_does_not_mask_the_standing_verdict() {
        let refused_run = |id: &str, at: &str| {
            json!({
                "id": id, "kind": "agent-run", "status": "closed", "opened_at": at,
                "metadata": { "packet": HELD_CAR, "step": "review", "outcome": "refused" },
            })
        };
        const MASK: &str = "5e571078-dcf0-4f61-84fd-235f8828bcd8";
        let (base, log) = held_car_stub_runs(
            "changes",
            "1".repeat(40),
            vec![refused_run(MASK, "2026-10-21T19:44:54.529670Z")],
        )
        .await;
        let dispatched = dispatch_held(&base)
            .await
            .expect("the standing changes verdict is a repair, under a verdict-less run");
        assert!(
            dispatched.prompt.contains("== REPAIR"),
            "{}",
            dispatched.prompt
        );
        let calls = log.calls.lock().unwrap().clone();
        let filed = calls
            .iter()
            .find(|(m, p, _)| m == "POST" && p == "/api/jobs")
            .map(|(_, _, b)| b.clone())
            .expect("the run is filed");
        assert_eq!(
            filed["metadata"]["repair"]["review"],
            json!(CAR_REVIEWER),
            "the repair names the run that carries the verdict, not the newest run"
        );

        // A RELEASE recorded after the changes still frees the car, even
        // with a verdict-less run newer than both: it is the newest run
        // carrying a verdict, and a release asks for no repair.
        const RELEASER: &str = "b0a7d0e5-6ba6-4bb8-8000-000000000000";
        let mut release = refused_run(RELEASER, "2026-10-21T20:00:00Z");
        release["metadata"]["outcome"] = json!("landed");
        release["metadata"][crate::review_verdict::REVIEW_KEY] =
            crate::review_verdict::review_record(
                &json!({ "id": HELD_CAR,
                         "metadata": { "branch":
                             "fix/dispatch-launch-bases-the-worktree-on-fetched-origin-main" } }),
                &"1".repeat(40),
                crate::review_verdict::RELEASE,
                "clean",
                "t",
            );
        let (base, log) = held_car_stub_runs(
            "changes",
            "1".repeat(40),
            vec![release, refused_run(MASK, "2026-10-21T21:00:00Z")],
        )
        .await;
        let text = format!("{:#}", dispatch_held(&base).await.expect_err("released"));
        assert!(text.contains("not a repair"), "{text}");
        assert!(text.contains("\"release\""), "{text}");
        assert!(text.contains("b0a7d0e5"), "names the releasing run: {text}");
        let calls = log.calls.lock().unwrap().clone();
        assert!(
            !calls
                .iter()
                .any(|(m, p, _)| p.ends_with("/claim") || (m == "POST" && p == "/api/jobs")),
            "nothing claimed and nothing filed: {calls:?}"
        );

        // A MALFORMED RECORD REFUSES; IT NEVER READS AS NO VERDICT
        // (review 3335b3aa B1). A newer run whose `review` key is present
        // but not an object — here the string "release" — must not be
        // skipped for the older `changes` at the head: that admitted a
        // REPAIR where origin/main refused the same input. It is the run
        // judged, and the refusal names it and calls its record malformed.
        const MALFORMED: &str = "ma1f0rmd-6ba6-4bb8-8000-000000000000";
        let mut garbled = refused_run(MALFORMED, "2026-10-21T21:00:00Z");
        garbled["metadata"][crate::review_verdict::REVIEW_KEY] = json!("release");
        let (base, log) = held_car_stub_runs("changes", "1".repeat(40), vec![garbled]).await;
        let text = format!(
            "{:#}",
            dispatch_held(&base)
                .await
                .expect_err("a malformed newer record refuses the repair")
        );
        assert!(text.contains("not a repair"), "{text}");
        assert!(text.contains("malformed"), "{text}");
        assert!(text.contains("ma1f0rmd"), "names the malformed run: {text}");
        let calls = log.calls.lock().unwrap().clone();
        assert!(
            !calls
                .iter()
                .any(|(m, p, _)| p.ends_with("/claim") || (m == "POST" && p == "/api/jobs")),
            "nothing claimed and nothing filed: {calls:?}"
        );
    }

    /// PURE: which review run is judged. Only a run opened on THIS car's
    /// review step and carrying a verdict counts, and the newest of those
    /// by `opened_at` wins; a verdict-less run is skipped however new.
    #[test]
    fn the_judged_review_run_is_the_newest_that_carries_a_verdict() {
        const CAR: &str = "ad9f940a-b436-4e68-8383-e9716a0bfb88";
        let run = |id: &str, at: &str, packet: &str, verdict: Option<&str>| {
            let mut r = json!({ "id": id, "kind": "agent-run", "opened_at": at,
                                "metadata": { "packet": packet, "step": "review" } });
            if let Some(v) = verdict {
                r["metadata"]["review"] = json!({ "car": packet, "verdict": v });
            }
            r
        };
        let runs = [
            run(
                "e207853d",
                "2026-10-20T02:25:23.187018Z",
                CAR,
                Some("changes"),
            ),
            run("5e571078", "2026-10-21T19:44:54.529670Z", CAR, None),
            run(
                "0e1sewhe",
                "2026-10-21T20:00:00Z",
                "e1sewhe1",
                Some("release"),
            ),
            run("01der000", "2026-10-19T00:00:00Z", CAR, Some("release")),
        ];
        let id = |r: Option<&Value>| r.and_then(|r| r["id"].as_str()).map(str::to_string);
        assert_eq!(id(newest_verdict_run(CAR, &runs)), Some("e207853d".into()));
        assert_eq!(id(newest_verdict_run(CAR, &runs[1..2])), None);
        assert_eq!(id(newest_verdict_run(CAR, &[])), None);

        // A PRESENT review key is a verdict to judge whatever its shape
        // (review 3335b3aa B1): a newer run whose record is a string, an
        // array, a number or null is chosen over the older `changes`, so
        // `repair_owed` refuses it as malformed instead of the older
        // verdict being admitted in its place.
        for malformed in [json!("release"), json!(["changes"]), json!(7), Value::Null] {
            let mut newer = run("ma1f0rmd", "2026-10-21T21:00:00Z", CAR, None);
            newer["metadata"]["review"] = malformed.clone();
            let with = [runs[0].clone(), newer];
            assert_eq!(
                id(newest_verdict_run(CAR, &with)),
                Some("ma1f0rmd".into()),
                "a present {malformed} record is judged, not skipped"
            );
        }
    }

    /// `--force` SKIPS THE REFUSAL, NEVER THE SECTION (backlog f2b4385a).
    /// Measured on origin/main 2026-10-19: the in-flight door's whole
    /// block sat under `if !force`, so a forced dispatch onto a packet
    /// whose held car a review sent back with changes never read that
    /// review, and the builder was briefed without the car, the head or
    /// the findings — it built the repair blind. Session B forced exactly
    /// that on 399ee6c3 on 2026-10-20 and wrote the repair context into
    /// the prompt by hand. Forced, the repair is read and briefed the same
    /// as unforced.
    #[tokio::test]
    async fn a_forced_dispatch_onto_a_car_owed_a_repair_still_briefs_the_repair() {
        let (base, log) = held_car_stub("changes", "1".repeat(40)).await;
        let prompt = dispatch_held_forced(&base, true)
            .await
            .expect("forced, and a repair")
            .prompt;
        let repair = prompt
            .find("== REPAIR")
            .expect("the repair section, forced");
        let invariants = prompt.find("== THE INVARIANTS").expect("the invariants");
        assert!(repair < invariants, "{prompt}");
        for want in [
            HELD_CAR,
            &"1".repeat(40),
            CAR_REVIEWER,
            "B1 (blocking): the private ref lock races a concurrent fetch.",
        ] {
            assert!(prompt.contains(want), "{want:?} in the brief:\n{prompt}");
        }
        let calls = log.calls.lock().unwrap().clone();
        let filed = calls
            .iter()
            .find(|(m, p, _)| m == "POST" && p == "/api/jobs")
            .map(|(_, _, b)| b.clone())
            .expect("the run is filed");
        assert_eq!(filed["metadata"]["repair"]["car"], json!(HELD_CAR));
    }

    /// …and a forced dispatch onto an open car NOT owed a repair is still
    /// admitted — `--force` is the operator's "build the rest" — with no
    /// REPAIR section, because there is no repair to name.
    #[tokio::test]
    async fn a_forced_dispatch_onto_a_car_not_owed_a_repair_is_admitted_without_one() {
        let (base, log) = held_car_stub("release", "1".repeat(40)).await;
        let prompt = dispatch_held_forced(&base, true)
            .await
            .expect("--force skips the in-flight refusal")
            .prompt;
        assert!(!prompt.contains("== REPAIR"), "{prompt}");
        let calls = log.calls.lock().unwrap().clone();
        let filed = calls
            .iter()
            .find(|(m, p, _)| m == "POST" && p == "/api/jobs")
            .map(|(_, _, b)| b.clone())
            .expect("the run is filed");
        assert!(filed["metadata"].get("repair").is_none(), "{filed}");
    }

    /// A FAILED READ IS NOT "NOT OWED" (backlog f2b4385a, review 097cb662
    /// B1). Measured on car 291c03be at 4123437a: when the cars list
    /// answered and the read of the car, or of its reviewer, then failed,
    /// `read_repair` returned the same `Err(String)` a "not owed"
    /// judgement does, and the forced arm `Some(_) | None => {}` dropped
    /// both — the run was filed with no `metadata.repair`, the builder got
    /// no REPAIR section, and nothing said why. The read now has three
    /// outcomes; unforced, both failures still refuse; forced, an unread
    /// car is SAID, naming the car and the read, while a car not owed a
    /// repair stays quiet as the car's excludes ask.
    #[tokio::test]
    async fn a_dispatch_tells_an_unread_car_from_one_not_owed_a_repair() {
        for failed in [
            format!("/api/jobs/{HELD_CAR}"),
            format!("/api/jobs/{CAR_REVIEWER}"),
        ] {
            // The read itself: Unread, naming the path, never NotOwed.
            let (base, _log) =
                held_car_stub_failing("changes", "1".repeat(40), Some(failed.clone())).await;
            let http = crate::sor_client::machine_client().unwrap();
            let read = read_item_cars(
                PACKET,
                |path| {
                    let (http, base) = (&http, base.as_str());
                    async move {
                        crate::sor_client::api_at(http, base, reqwest::Method::GET, &path, None)
                            .await
                    }
                },
                |_| Ok("1".repeat(40)),
            )
            .await
            .expect("the cars list answered");
            let (car, judged) = read.in_flight.expect("the held car is in flight");
            match &judged {
                RepairRead::Unread(why) => assert!(why.contains(&failed), "{why}"),
                other => panic!("a failed read of {failed} judged as {other:?}"),
            }

            // Unforced: refused, saying the read failed.
            let err = dispatch_held(&base).await.expect_err("refused unforced");
            let text = format!("{err:#}");
            assert!(text.contains("ALREADY A CAR"), "{text}");
            assert!(text.contains("could not be read"), "{text}");

            // Forced: admitted with no repair, and the door SAYS so.
            let (repair, said) =
                in_flight_door(PACKET, Some((car, judged)), true).expect("forced is admitted");
            assert_eq!(repair, None);
            let said = said.expect("an unread repair is said, not swallowed");
            for want in [&HELD_CAR[..8], failed.as_str(), "no REPAIR section"] {
                assert!(said.contains(want), "{want:?} in {said}");
            }
            let (base, log) =
                held_car_stub_failing("changes", "1".repeat(40), Some(failed.clone())).await;
            let prompt = dispatch_held_forced(&base, true)
                .await
                .expect("--force skips the refusal")
                .prompt;
            assert!(!prompt.contains("== REPAIR"), "{prompt}");
            let calls = log.calls.lock().unwrap().clone();
            let filed = calls
                .iter()
                .find(|(m, p, _)| m == "POST" && p == "/api/jobs")
                .map(|(_, _, b)| b.clone())
                .expect("the run is filed");
            assert!(filed["metadata"].get("repair").is_none(), "{filed}");
        }

        // A car read in full and judged not owed: forced, admitted and
        // QUIET; unforced, refused as before.
        let (base, _log) = held_car_stub("release", "1".repeat(40)).await;
        let http = crate::sor_client::machine_client().unwrap();
        let read = read_item_cars(
            PACKET,
            |path| {
                let (http, base) = (&http, base.as_str());
                async move {
                    crate::sor_client::api_at(http, base, reqwest::Method::GET, &path, None).await
                }
            },
            |_| Ok("1".repeat(40)),
        )
        .await
        .expect("the cars list answered");
        let (car, judged) = read.in_flight.expect("the held car is in flight");
        assert!(matches!(judged, RepairRead::NotOwed(_)), "{judged:?}");
        assert!(in_flight_door(PACKET, Some((car.clone(), judged.clone())), false).is_err());
        assert_eq!(
            in_flight_door(PACKET, Some((car, judged)), true),
            Ok((None, None))
        );
        assert_eq!(in_flight_door(PACKET, None, false), Ok((None, None)));
    }

    /// A failed or partial review listing is no judgement, even when
    /// the car's pointer still names a readable CHANGES run (024e1227).
    #[tokio::test]
    async fn repair_listing_failures_are_unread_in_both_briefing_doors() {
        let query = review_runs_query(HELD_CAR);
        let cases = [
            ("transport", Some(query.clone()), None),
            ("shape", None, Some(json!({ "data": {}, "total": 1 }))),
            ("partial", None, Some(json!({ "data": [], "total": 1 }))),
            ("missing total", None, Some(json!({ "data": [] }))),
        ];
        let mut failures = Vec::new();
        for (label, fail, listing) in cases {
            let (base, _) = held_car_stub_config(
                boss_jobs::car::BACKLOG_ITEM,
                "changes",
                "1".repeat(40),
                Vec::new(),
                fail,
                listing,
            )
            .await;
            let http = crate::sor_client::machine_client().unwrap();
            let fetch = |path: String| {
                let (http, base) = (&http, base.as_str());
                async move {
                    crate::sor_client::api_at(http, base, reqwest::Method::GET, &path, None).await
                }
            };
            let read = read_item_cars(PACKET, &fetch, |_| Ok("1".repeat(40)))
                .await
                .expect("cars list answered");
            let (car, judged) = read.in_flight.expect("held car");
            println!("{label} actual repair read: {judged:?}");
            if !matches!(&judged, RepairRead::Unread(why) if why.contains(&query)) {
                failures.push(format!(
                    "{label}: listing failure was not Unread: {judged:?}"
                ));
            }
            let unforced = in_flight_door(PACKET, Some((car.clone(), judged.clone())), false);
            if !matches!(unforced, Err(ref why) if why.contains(&query)) {
                failures.push(format!(
                    "{label}: unforced did not refuse the unread listing"
                ));
            }
            let forced = in_flight_door(PACKET, Some((car, judged)), true).unwrap();
            if forced.0.is_some()
                || !forced
                    .1
                    .as_deref()
                    .is_some_and(|why| why.contains(&query) && why.contains("no REPAIR section"))
            {
                failures.push(format!(
                    "{label}: forced did not say why no repair was judged"
                ));
            }
            let brief =
                crate::brief::repair_for(&json!({ "id": PACKET }), &fetch, |_| Ok("1".repeat(40)))
                    .await;
            if !matches!(brief, Err(ref why) if why.contains(&query) && why.contains("no REPAIR section"))
            {
                failures.push(format!(
                    "{label}: hand brief did not say the unread listing"
                ));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// WHAT IS ALREADY NAMED reaches the one who spends the run (backlog
    /// 7562d7a0, 65a753b7). Measured 2026-09-24: 56727f95 was dispatched
    /// with every buildable car of its plan landed as `partial_item`
    /// cars, which no door reads, and run b072e827 spent itself finding
    /// that out. Those cars are read BEFORE the claim — so the warning
    /// is on stderr while nothing is held — and named in the brief,
    /// between the packet and its invariants.
    #[tokio::test]
    async fn the_landed_parts_of_a_packet_are_named_in_its_brief() {
        let part = json!({
            "data": [{
                "id": "0d9163d3-0000-4000-8000-000000000001",
                "status": "closed",
                "metadata": {
                    "partial_item": PACKET,
                    "branch": "feat/a-correction-names-what-it-corrects",
                    "merge_ref": "5d1e2f3a4b5c",
                    "outcome": "merged",
                    "summary": "POST /api/jobs/{id}/steps/{step_id}/corrections with its three refusals.",
                },
            }],
            "total": 1,
        });
        let (base, log) = {
            let row = row_with_block();
            let packet = packet_without_projection();
            let run: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
            serve(move |method, path, target, body| match (method, path) {
                ("GET", "/api/jobs/assignments") => no_urgent_work(),
                ("GET", p) if p == format!("/api/jobs/{PACKET}") => ("200 OK", packet.to_string()),
                ("GET", "/api/tenant/edit-level") => (
                    "200 OK",
                    json!({ "edit_level": Value::Null, "manifest": "t.toml" }).to_string(),
                ),
                ("GET", "/api/jobs") if target.contains("partial_item") => {
                    ("200 OK", part.to_string())
                }
                ("GET", "/api/jobs") => ("200 OK", json!({ "data": [], "total": 0 }).to_string()),
                ("GET", "/api/workflows/backlog-item") => ("200 OK", row.to_string()),
                ("GET", "/api/agents") => ("200 OK", live_agents().to_string()),
                ("POST", p) if p.ends_with("/claim") => {
                    ("200 OK", json!({ "status": "active" }).to_string())
                }
                ("POST", "/api/jobs") => {
                    let mut filed = body.clone();
                    filed["id"] = json!(RUN);
                    filed["steps"] = json!([
                        { "id": "run-briefed", "spec_slug": "briefed", "status": "ready",
                          "metadata": { "authority_role": "platform-admin" } },
                        unplaced_building(),
                    ]);
                    *run.lock().unwrap() = Some(filed);
                    ("201 Created", json!({ "id": RUN }).to_string())
                }
                ("GET", p) if p == format!("/api/jobs/{RUN}") => {
                    match run.lock().unwrap().clone() {
                        Some(r) => ("200 OK", r.to_string()),
                        None => ("404 Not Found", "no such job".into()),
                    }
                }
                ("PUT", p) if p.starts_with(&format!("/api/jobs/{RUN}/steps/")) => {
                    kept_placement(&run, RUN, method, p, body).unwrap_or_else(|| run_step_put(body))
                }
                ("PATCH", p) if p.contains("/steps/") => {
                    stub_merge(&run, RUN, p, body);
                    ("204 No Content", String::new())
                }
                _ => ("404 Not Found", format!("unstubbed {method} {target}")),
            })
            .await
        };
        let prompt = dispatch_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            PACKET,
            Some("build"),
            None,
            &Overrides::default(),
            false,
            "claude@algedonic.dev",
            "emp-david",
            "h",
            BriefSource::Rendered,
        )
        .await
        .expect("a landed part is evidence, not a refusal")
        .prompt;

        let named = prompt
            .find("== ALREADY NAMED")
            .expect("the section is in the brief");
        let packet = prompt.find("== THE PACKET").expect("the packet");
        let invariants = prompt.find("== THE INVARIANTS").expect("the invariants");
        assert!(packet < named && named < invariants, "{prompt}");
        assert!(
            prompt.contains(
                "0d9163d3 feat/a-correction-names-what-it-corrects — landed at 5d1e2f3a4b5c"
            ),
            "{prompt}"
        );
        assert!(prompt.contains("with its three refusals"), "{prompt}");

        let calls = log.calls.lock().unwrap().clone();
        let read = calls
            .iter()
            .position(|(m, p, _)| m == "GET" && p.contains("partial_item"))
            .expect("the partial cars are read");
        let claim = calls
            .iter()
            .position(|(_, p, _)| p.ends_with("/claim"))
            .expect("claimed");
        assert!(read < claim, "read while nothing is held: {calls:?}");
    }

    /// The run packet as `--report` reads it, with `reported` in the
    /// given state.
    fn run_packet(reported_status: &str) -> Value {
        json!({
            "id": RUN,
            "kind": "agent-run",
            "title": "builder run: Agent controls car 3",
            "status": "open",
            "metadata": {
                "packet": PACKET, "step": "build", "agent": "claude@algedonic.dev",
                "model": "opus-5[1m]", "budget_usd": 5, "effort": "high",
                "opened_at": "2026-09-18T17:00:00Z",
            },
            "steps": [
                { "id": "run-claimed", "spec_slug": "claimed", "status": "completed", "metadata": {} },
                { "id": "run-briefed", "spec_slug": "briefed", "status": "completed",
                  "completed_at": "2026-09-18T17:05:00Z", "metadata": { "prompt_bytes": "4242" } },
                { "id": "run-building", "spec_slug": "building", "status": "completed",
                  "metadata": { "result": "gated" } },
                { "id": "run-reported", "spec_slug": "reported", "status": reported_status,
                  "metadata": { "authority_role": "platform-admin" } },
            ],
        })
    }

    /// The report's stub: the run, the agents registry, and the three
    /// writes answered.
    async fn report_stub(run: Value) -> (String, Log) {
        serve(move |method, path, target, body| match (method, path) {
            ("GET", p) if p == format!("/api/jobs/{RUN}") => ("200 OK", run.to_string()),
            ("PATCH", p) if p == format!("/api/jobs/{RUN}/metadata") => {
                ("204 No Content", String::new())
            }
            ("PATCH", p) if p.starts_with(&format!("/api/jobs/{RUN}/steps/")) => {
                ("204 No Content", String::new())
            }
            ("PUT", p) if p.starts_with(&format!("/api/jobs/{RUN}/steps/")) => run_step_put(body),
            ("GET", "/api/agents") => (
                "200 OK",
                json!({ "data": [{ "id": "agent-claude", "aliases": ["claude@algedonic.dev"],
                                   "default_model": "opus-5[1m]" }], "total": 1 })
                .to_string(),
            ),
            ("POST", "/api/agent-runs") => (
                "200 OK",
                json!({ "recorded": true, "run": { "run_id": RUN, "usd_micros": 4_200_000 } })
                    .to_string(),
            ),
            ("PUT", p) if p == format!("/api/agent-runs/{RUN}/profile") => {
                ("200 OK", json!({ "run_id": RUN }).to_string())
            }
            _ => ("404 Not Found", format!("unstubbed {method} {target}")),
        })
        .await
    }

    /// A BATCH ON ONE TRANSCRIPT (backlog 4f74727b): the report counts
    /// from the later of the run's start and the last report already
    /// metered from the same file, read off `agent_runs` since the run
    /// began — never from line 1, which recorded each batched run as the
    /// file's running total.
    #[tokio::test]
    async fn a_report_bounds_its_slice_at_the_last_report_from_the_same_transcript() {
        let path = std::path::PathBuf::from("/h/.claude/projects/p/s/subagents/agent-abb.jsonl");
        let transcript = path.display().to_string();
        let run = run_packet("ready");
        let (base, log) = serve(move |method, p, _target, _body| match (method, p) {
            ("GET", p) if p == format!("/api/jobs/{RUN}") => ("200 OK", run.to_string()),
            ("GET", "/api/agent-runs") => (
                "200 OK",
                json!([
                    // A sibling of the batch, reported after this run
                    // began: this run's turns come after it.
                    { "run_id": "412cd6e5", "finished_at": "2026-09-18T17:20:00Z",
                      "detail": { "metered": { "transcript": transcript } } },
                    // Another agent's file: not a bound.
                    { "run_id": "5cbc1e28", "finished_at": "2026-09-18T17:40:00Z",
                      "detail": { "metered": { "transcript": "/h/x/subagents/agent-zzz.jsonl" } } },
                ])
                .to_string(),
            ),
            _ => ("404 Not Found", String::new()),
        })
        .await;
        let now: chrono::DateTime<chrono::Utc> = "2026-09-18T19:00:00Z".parse().unwrap();
        let slice = transcript_slice_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            "claude@algedonic.dev",
            RUN,
            &path,
            now,
        )
        .await
        .expect("bounded");
        assert_eq!(slice.after, Some("2026-09-18T17:20:00Z".parse().unwrap()));
        assert_eq!(slice.after_by.as_deref(), Some("report of run 412cd6e5"));
        assert_eq!(slice.until, Some(now));
        // The rows asked for are the ones finished since the run began
        // (briefed's stamp), spelled with `Z` so no `+` reaches a query.
        let calls = log.calls.lock().unwrap().clone();
        assert!(
            calls.iter().any(|(m, t, _)| m == "GET"
                && t == "/api/agent-runs?since=2026-09-18T17:05:00.000Z&limit=1000"),
            "{calls:?}"
        );
    }

    /// A PAGE IS NOT THE LIST (backlog 11a0998a): the listing's `total`
    /// says whether the rows the slice is bounded from are all of them.
    /// Fewer rows than the total is refused — the report then records
    /// no meter rather than a slice bounded from part of the table — and
    /// a page that holds the whole total is read however it is spelled.
    #[tokio::test]
    async fn the_slice_is_refused_when_the_listing_total_says_the_page_is_partial() {
        let path = std::path::PathBuf::from("/h/.claude/projects/p/s/subagents/agent-abb.jsonl");
        let transcript = path.display().to_string();
        let now: chrono::DateTime<chrono::Utc> = "2026-09-18T19:00:00Z".parse().unwrap();
        for (total, whole) in [(2, true), (3, false)] {
            let run = run_packet("ready");
            let transcript = transcript.clone();
            let (base, _log) = serve(move |method, p, _target, _body| match (method, p) {
                ("GET", p) if p == format!("/api/jobs/{RUN}") => ("200 OK", run.to_string()),
                ("GET", "/api/agent-runs") => (
                    "200 OK",
                    json!({ "data": [
                        { "run_id": "412cd6e5", "finished_at": "2026-09-18T17:20:00Z",
                          "detail": { "metered": { "transcript": transcript } } },
                        { "run_id": "5cbc1e28", "finished_at": "2026-09-18T17:40:00Z",
                          "detail": {} },
                    ], "total": total })
                    .to_string(),
                ),
                _ => ("404 Not Found", String::new()),
            })
            .await;
            let got = transcript_slice_at(
                &crate::sor_client::machine_client().unwrap(),
                &base,
                "claude@algedonic.dev",
                RUN,
                &path,
                now,
            )
            .await;
            match whole {
                true => assert_eq!(
                    got.expect("the whole list").after_by.as_deref(),
                    Some("report of run 412cd6e5")
                ),
                false => {
                    let why = format!("{:#}", got.expect_err("a partial page"));
                    assert!(why.contains("2 agent_runs rows"), "{why}");
                    assert!(why.contains("answered of 3"), "{why}");
                }
            }
        }
    }

    /// THE WORK PROFILE RIDES THE REPORT (backlog 2f23f4c6): a metered
    /// run's profile is PUT beside its record, keyed on the run id —
    /// telemetry, so it is written whether or not the run has reached
    /// a terminal — and the record carries its call count.
    #[tokio::test]
    async fn a_metered_report_records_the_runs_work_profile_beside_its_record() {
        let (base, log) = report_stub(run_packet("ready")).await;
        let profile = boss_jobs::agent_runs::WorkProfile {
            tool_calls: 57,
            calls_before_first_edit: Some(21),
            searches: 20,
            empty_searches: 1,
            ..Default::default()
        };
        let report = Report {
            summary: "packet cb78818d, branch feat/x".into(),
            spend_usd: None,
            tokens: None,
            meter: Some(crate::transcript_usage::Metered {
                path: "/p/s/subagents/agent-a1.jsonl".into(),
                usage: crate::transcript_usage::Usage {
                    input: 4,
                    output: 6,
                    turns: 2,
                    ..Default::default()
                },
                models: crate::transcript_usage::RunModels::default(),
                profile: profile.clone(),
                slice: Default::default(),
            }),
        };
        report_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            RUN,
            &report,
            None,
            "claude@algedonic.dev",
            "2026-09-18T19:00:00Z".parse().unwrap(),
        )
        .await
        .expect("reports");
        let calls = log.calls.lock().unwrap().clone();
        let put = calls
            .iter()
            .find(|(m, p, _)| m == "PUT" && p.as_str() == format!("/api/agent-runs/{RUN}/profile"))
            .unwrap_or_else(|| panic!("no profile PUT among {calls:?}"));
        let sent: boss_jobs::agent_runs::WorkProfile =
            serde_json::from_value(put.2.clone()).expect("the body is a WorkProfile");
        assert_eq!(sent, profile);
        let rec = calls
            .iter()
            .find(|(m, p, _)| m == "POST" && p == "/api/agent-runs")
            .expect("the run is recorded too");
        assert_eq!(rec.2["tool_calls"], 57);
    }

    /// The handback, end to end: the packet holds the report, `reported`
    /// is completed with the row's own fields, and agent_runs holds the
    /// finish under the run's id with the CPU as its registered id.
    #[tokio::test]
    async fn a_report_lands_on_the_packet_the_step_and_the_run_record() {
        let (base, log) = report_stub(run_packet("ready")).await;
        let report = Report {
            summary: "packet cb78818d, branch feat/x, sha abc1234, gate e47f2238".into(),
            spend_usd: Some(4.2),
            meter: None,
            tokens: Some(Tokens::Split {
                input: 740_000,
                output: 21_000,
            }),
        };
        report_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            RUN,
            &report,
            None,
            "claude@algedonic.dev",
            "2026-09-18T19:00:00Z".parse().unwrap(),
        )
        .await
        .expect("reports");

        let calls = log.calls.lock().unwrap().clone();
        let seq: Vec<(String, String)> = calls
            .iter()
            .map(|(m, p, _)| (m.clone(), p.split('?').next().unwrap().to_string()))
            .collect();
        assert_eq!(
            seq,
            vec![
                ("GET".to_string(), format!("/api/jobs/{RUN}")),
                ("PATCH".to_string(), format!("/api/jobs/{RUN}/metadata")),
                // `reported` completes as TWO writes (e39a9d2a): its
                // fields through the step merge door, then the status.
                (
                    "PATCH".to_string(),
                    format!("/api/jobs/{RUN}/steps/run-reported/metadata")
                ),
                (
                    "PUT".to_string(),
                    format!("/api/jobs/{RUN}/steps/run-reported")
                ),
                ("GET".to_string(), "/api/agents".to_string()),
                ("POST".to_string(), "/api/agent-runs".to_string()),
            ],
            "the packet record first, then the step, then the finish record"
        );
        let patch = &calls[1].2;
        assert_eq!(
            patch["report"],
            "packet cb78818d, branch feat/x, sha abc1234, gate e47f2238"
        );
        assert_eq!(patch["spend_usd"], 4.2);
        assert_eq!(patch["tokens"], 761_000);
        let merged = &calls[2].2;
        assert_eq!(merged["summary"], patch["report"]);
        assert_eq!(merged["spend_usd"], "4.2");
        assert_eq!(merged["tokens"], "761000");
        assert!(
            merged.get("authority_role").is_none(),
            "only the fields travel; the stored keys stay where they are: {merged}"
        );
        assert_eq!(calls[3].2, json!({ "status": "completed" }));
        let rec = &calls[5].2;
        assert_eq!(rec["run_id"], RUN);
        assert_eq!(rec["actor_id"], "agent-claude");
        assert_eq!(rec["job_id"], PACKET);
        assert_eq!(rec["started_at"], "2026-09-18T17:05:00Z");
        assert_eq!(rec["input_tokens"], 740_000);
        assert_eq!(rec["detail"]["reported_spend_usd"], 4.2);
        // What the run was dispatched at, and how it went — the two
        // halves of reliability-vs-cost (backlog 8f1de7bf).
        assert_eq!(rec["detail"]["effort"], "high");
        assert_eq!(rec["outcome"], "success", "`building` reached gated");
    }

    /// The report frees a green run's worktree target and records the
    /// bytes on the packet (backlog 4e17c49d) — over a temp root, never
    /// the pod's /scratch — and the cost record still follows.
    #[tokio::test]
    async fn a_green_runs_report_frees_its_scratch_target_and_records_the_bytes() {
        let mut run = run_packet("ready");
        run["steps"][2]["metadata"]["gate_run"] = json!({ "branch": "fix/x" });
        let (base, log) = report_stub(run).await;
        let root = boss_testing::scratch_dir("dispatch-report-scratch");
        let seed = root.join("target");
        std::fs::create_dir_all(seed.join("debug")).unwrap();
        let target = root.join("target-agent-a1");
        std::fs::create_dir_all(target.join("debug")).unwrap();
        std::fs::write(target.join("debug/libx.rlib"), vec![1u8; 32 * 1024]).unwrap();
        let scratch = crate::scratch_target::Scratch {
            root: root.clone(),
            seed: seed.clone(),
            porcelain: Some(
                "worktree /work/boss\nHEAD 1\nbranch refs/heads/main\n\n\
                 worktree /work/boss/.claude/worktrees/agent-a1\nHEAD 2\nbranch refs/heads/fix/x\n"
                    .into(),
            ),
        };
        report_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            RUN,
            &Report {
                summary: "handback".into(),
                spend_usd: None,
                meter: None,
                tokens: Some(Tokens::Total(1000)),
            },
            Some(&scratch),
            "claude@algedonic.dev",
            "2026-09-18T19:00:00Z".parse().unwrap(),
        )
        .await
        .expect("reports");
        assert!(!target.exists(), "the green run's target is freed");
        assert!(seed.exists(), "the seed stands");
        let calls = log.calls.lock().unwrap().clone();
        let rec = calls
            .iter()
            .find_map(|(m, _, b)| (m == "PATCH").then(|| b.get("scratch_target")).flatten())
            .expect("scratch_target on the packet");
        assert!(
            rec["freed_bytes"].as_u64().unwrap_or(0) >= 32 * 1024,
            "{rec}"
        );
        assert_eq!(rec["path"], target.display().to_string());
        assert!(
            calls.iter().any(|(m, _, _)| m == "POST"),
            "the cost record still follows: {calls:?}"
        );
    }

    /// A DEPARTED RUN'S REPORT RELEASES ITS WORKTREE (backlog f8d2bffc,
    /// design 777016f1 car 1): a gated run whose tree is clean, its head
    /// on the forge and locked by the tooling, has its tree removed by
    /// the report, and `worktree_release` — the bytes, why it was done —
    /// rides the run. A real git tree under the test's own scratch dir.
    #[tokio::test]
    async fn a_departed_runs_report_releases_its_worktree_and_records_it() {
        let f = crate::worktree_release::tests::fixture("dispatch-report", Some("git"));
        let mut run = run_packet("ready");
        run["steps"][2]["metadata"]["gate_run"] = json!({
            "branch": "fix/x", "sha": f.head, "worktree": f.tree.display().to_string(),
        });
        let (base, log) = report_stub(run).await;
        let root = boss_testing::scratch_dir("dispatch-report-worktree-scratch");
        let scratch = crate::scratch_target::Scratch {
            root: root.clone(),
            seed: root.join("target"),
            porcelain: None,
        };
        report_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            RUN,
            &Report {
                summary: "handback".into(),
                spend_usd: None,
                meter: None,
                tokens: Some(Tokens::Total(1000)),
            },
            Some(&scratch),
            "claude@algedonic.dev",
            "2026-11-09T19:00:00Z".parse().unwrap(),
        )
        .await
        .expect("reports");
        assert!(!f.tree.exists(), "the departed run's tree is released");
        let calls = log.calls.lock().unwrap().clone();
        let rec = calls
            .iter()
            .find_map(|(m, _, b)| {
                (m == "PATCH")
                    .then(|| b.get(crate::worktree_release::KEY))
                    .flatten()
            })
            .expect("worktree_release on the packet");
        assert!(
            rec["released_bytes"].as_u64().unwrap_or(0) >= 16 * 1024,
            "{rec}"
        );
        assert_eq!(rec["departed"], "gated");
        assert_eq!(rec["worktree"], f.tree.display().to_string());
    }

    /// A run that has reached no terminal POSTS no cost row: the
    /// `outcome` column would have to assert something the packet does
    /// not say, and the row is insert-once, so the assertion would
    /// stick. The report still rides the packet, and so does the finish
    /// record, WITHOUT an outcome (backlog bb32b2a0) — the landing rule
    /// posts it when the green opens `reported`, because nothing ever
    /// sent the second `--report` that used to be the only writer.
    #[tokio::test]
    async fn a_report_before_any_terminal_records_no_outcome_it_cannot_read() {
        let mut run = run_packet("pending");
        run["steps"][2] = json!({ "id": "run-building", "spec_slug": "building",
                                  "status": "ready", "metadata": {} });
        let (base, log) = report_stub(run).await;
        report_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            RUN,
            &Report {
                summary: "handback".into(),
                spend_usd: None,
                meter: None,
                tokens: Some(Tokens::Total(1000)),
            },
            None,
            "claude@algedonic.dev",
            "2026-09-18T19:00:00Z".parse().unwrap(),
        )
        .await
        .expect("reports");
        let calls = log.calls.lock().unwrap().clone();
        assert!(
            calls
                .iter()
                .any(|(m, p, _)| m == "PATCH" && p.ends_with("/metadata")),
            "the handback is still on the packet: {calls:?}"
        );
        assert!(
            !calls.iter().any(|(m, _, _)| m == "POST"),
            "no row asserting an outcome the run has not reached: {calls:?}"
        );
        // ONE write carries both (review de8a09bd B2): the landing rule
        // fires on `report`, so a record written after it could miss a
        // green that fell between the two.
        let packet_writes: Vec<&Value> = calls
            .iter()
            .filter(|(m, p, _)| m == "PATCH" && p == &format!("/api/jobs/{RUN}/metadata"))
            .map(|(_, _, b)| b)
            .collect();
        assert_eq!(packet_writes.len(), 1, "one packet write: {calls:?}");
        assert_eq!(packet_writes[0]["report"], "handback");
        let stored = &packet_writes[0][FINISH_RECORD_KEY];
        assert!(
            stored.is_object(),
            "the finish record rides the report's own write: {calls:?}"
        );
        assert!(
            stored.get("outcome").is_none(),
            "an outcome the run has not reached is left out, not guessed: {stored}"
        );
        assert_eq!(stored["run_id"], RUN);
        assert_eq!(stored["actor_id"], "agent-claude");
        assert_eq!(stored["total_tokens"], 1000);
        let parsed: Result<boss_jobs::agent_runs::NewAgentRun, _> = {
            let mut landed = stored.clone();
            landed["outcome"] = json!("success");
            serde_json::from_value(landed)
        };
        assert!(
            parsed.is_ok(),
            "with the landing's outcome it is a record the door takes: {parsed:?}"
        );
    }

    /// The landing rule posts what `--report` stores (backlog bb32b2a0):
    /// the key it reads is [`FINISH_RECORD_KEY`], the outcome it fills
    /// is what [`run_outcome`] reads off every terminal that opens
    /// `reported` (`gated`, `delivered`), and the branch it fills is read
    /// from the same evidence [`run_branch`] reads. Two files, one fact
    /// each side reads (CLAUDE.md §9a).
    #[test]
    fn the_landing_rule_posts_the_record_report_stores() {
        let path = boss_testing::repo_root()
            .join("infra/dispatcher/rules")
            .join(format!("{LANDING_RULE}.toml"));
        let text = std::fs::read_to_string(&path).expect("the rule is authored");
        let rule: toml::Value = toml::from_str(&text).expect("the rule parses");
        let args = &rule["rule"][0]["do"][0]["args"];
        let lit = |k: &str| -> String {
            serde_json::from_str(
                args[k]
                    .as_str()
                    .unwrap_or_else(|| panic!("{k} is authored")),
            )
            .unwrap_or_else(|e| panic!("{k} is a string literal: {e}"))
        };
        assert_eq!(lit("post_to"), "/api/agent-runs");
        assert_eq!(lit("post_record"), FINISH_RECORD_KEY);
        let fields: Value = serde_json::from_str(&lit("post_fields")).expect("post_fields");
        for result in ["gated", "delivered"] {
            let mut run = run_packet("ready");
            run["steps"][2]["metadata"]["result"] = json!(result);
            assert_eq!(
                fields["outcome"].as_str(),
                run_outcome(&run),
                "`reported` opens on {result}, and the rule posts that outcome"
            );
        }
        let fill: Value = serde_json::from_str(&lit("post_fill")).expect("post_fill");
        assert_eq!(fill["branch"]["step"], BUILDING_SLUG);
        for key in ["gate_run", "car"] {
            let mut run = run_packet("ready");
            run["steps"][2]["metadata"][key] = json!({ "branch": "fix/x" });
            let pointer = format!("/metadata/{key}/branch");
            assert!(
                fill["branch"]["from"]
                    .as_array()
                    .expect("from is a list")
                    .iter()
                    .any(|p| p.as_str() == Some(pointer.as_str())),
                "the rule reads {pointer}"
            );
            assert_eq!(run_branch(&run).as_deref(), Some("fix/x"), "{key}");
        }
    }

    /// A run with no terminal is told the verb that ends it, and ONLY
    /// that (backlog 73abfb3a, 2026-09-26). Run d71ea876 was stopped at
    /// David's direction before anything was built; its --report printed
    /// "`reported` is pending — it opens on the gate's green" FIRST, and
    /// the reader acted on that line and filed an item asking for a
    /// terminal `refused` already is. A run that never gates never sees
    /// that green, so the line was untrue of it, and it stood in front
    /// of the one line that named the door. What the verb prints is
    /// composed here exactly as `report_with_receipt_at` composes it.
    #[test]
    fn a_report_on_a_run_with_no_terminal_names_refused_and_never_the_gates_green() {
        let mut run = run_packet("pending");
        run["steps"][2] = json!({ "id": "run-building", "spec_slug": "building",
                                  "status": "ready", "metadata": {} });
        let short = &RUN[..8];
        let printed: Vec<String> = reported_waiting_line(short, "pending", &run)
            .into_iter()
            .chain(run_outcome(&run).is_none().then(|| no_terminal_line(short)))
            .collect();
        let out = printed.join("\n");
        assert!(
            out.contains("result=refused"),
            "the output must name the terminal that ends a stopped run: {out}"
        );
        assert!(
            out.contains("operator's direction"),
            "a stop at the operator's direction must see itself in the door: {out}"
        );
        assert!(
            !out.contains("gate's green"),
            "a run with no terminal is not waiting on a green: {out}"
        );

        // The gate-green line stays true where it is true: `building`
        // closed `gated`, and `reported` has not opened yet.
        let gated = run_packet("pending");
        let line = reported_waiting_line(short, "pending", &gated).expect("a line for a gated run");
        assert!(line.contains("gate's green"), "{line}");

        // A run that ships no car has no gate: `delivered` is what opens it.
        let mut delivered = run_packet("pending");
        delivered["steps"][2]["metadata"]["result"] = json!("delivered");
        let line = reported_waiting_line(short, "pending", &delivered)
            .expect("a line for a delivered run");
        assert!(!line.contains("gate's green"), "{line}");

        // And a run that ended `refused` is not told to wait on a green
        // either: `reported` never opens for it.
        let mut refused = run_packet("pending");
        refused["steps"][2]["metadata"]["result"] = json!("refused");
        let line =
            reported_waiting_line(short, "pending", &refused).expect("a line for a refused run");
        assert!(!line.contains("gate's green"), "{line}");
        assert!(line.contains("`refused`"), "{line}");
    }

    /// A report sent before the green is not asked for twice (backlog
    /// b951c00a, 2026-09-28). The lines used to end "run --report again
    /// once the run is at reported"; six runs were re-reported by hand
    /// that day, 32 to 113 minutes after their green, holding slots at
    /// the cap. Neither the waiting line nor the no-terminal door asks
    /// for a second report now — each names the rule that lands it.
    #[test]
    fn a_report_before_the_green_is_never_asked_for_again() {
        let short = &RUN[..8];
        let mut delivered = run_packet("pending");
        delivered["steps"][2]["metadata"]["result"] = json!("delivered");
        let lines = [
            reported_waiting_line(short, "pending", &run_packet("pending"))
                .expect("a line for a gated run"),
            reported_waiting_line(short, "pending", &delivered)
                .expect("a line for a delivered run"),
            no_terminal_line(short),
        ];
        for line in &lines {
            assert!(
                !line.contains("--report again") && !line.contains("run --report"),
                "no line asks for a second report: {line}"
            );
            assert!(
                line.contains(LANDING_RULE),
                "each names the rule that lands it: {line}"
            );
        }
    }

    /// The rule the lines name is one the tree authors, and it lands
    /// `reported` from the packet's `report` — the key `report_patch`
    /// writes. Two files, one fact each side reads (CLAUDE.md §9a).
    #[test]
    fn the_landing_rule_the_report_names_is_authored() {
        let path = boss_testing::repo_root()
            .join("infra/dispatcher/rules")
            .join(format!("{LANDING_RULE}.toml"));
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{} is authored: {e}", path.display()));
        let rule: toml::Value = toml::from_str(&text).expect("the rule parses");
        let rule = &rule["rule"][0];
        assert_eq!(rule["name"].as_str(), Some(LANDING_RULE));
        let args = &rule["do"][0]["args"];
        assert_eq!(
            args["step"].as_str(),
            Some(format!("\"{REPORTED_SLUG}\"").as_str())
        );
        let patched = report_patch(&Report {
            summary: "s".into(),
            spend_usd: Some(1.0),
            tokens: Some(Tokens::Total(1)),
            meter: None,
        });
        let requires = args["requires"]
            .as_str()
            .expect("requires")
            .trim_matches('"');
        assert!(
            patched.get(requires).is_some(),
            "the rule lands from `{requires}`, which --report writes: {patched}"
        );
    }

    /// A GREEN BETWEEN THE READ AND THE WRITE (backlog 9f9eee7d, review
    /// de8a09bd N2). `--report` reads the run with no terminal; the
    /// gate's green then lands it — `building` closes `gated`,
    /// `reported` opens, and the landing rule fires on a packet holding
    /// no report, so it leaves the step alone — and only then does the
    /// report's PATCH arrive. The stub answers the first read before the
    /// green and every later read after it. Nothing fires again for that
    /// `reported`, so unless `--report` itself lands it, the run holds
    /// a slot with its report on the packet.
    #[tokio::test]
    async fn a_green_between_the_reports_read_and_its_write_still_lands_the_run() {
        let mut before = run_packet("pending");
        before["steps"][2] = json!({ "id": "run-building", "spec_slug": "building",
                                     "status": "active", "metadata": {} });
        let after = run_packet("ready");
        let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (base, log) = {
            let reads = reads.clone();
            serve(move |method, path, target, body| match (method, path) {
                ("GET", p) if p == format!("/api/jobs/{RUN}") => {
                    let n = reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    ("200 OK", if n == 0 { &before } else { &after }.to_string())
                }
                ("PATCH", p) if p.starts_with(&format!("/api/jobs/{RUN}/")) => {
                    ("204 No Content", String::new())
                }
                ("PUT", p) if p.starts_with(&format!("/api/jobs/{RUN}/steps/")) => {
                    run_step_put(body)
                }
                ("GET", "/api/agents") => (
                    "200 OK",
                    json!({ "data": [{ "id": "agent-claude", "aliases": ["claude@algedonic.dev"],
                                       "default_model": "opus-5[1m]" }], "total": 1 })
                    .to_string(),
                ),
                ("POST", "/api/agent-runs") => (
                    "200 OK",
                    json!({ "recorded": true, "run": { "run_id": RUN } }).to_string(),
                ),
                _ => ("404 Not Found", format!("unstubbed {method} {target}")),
            })
            .await
        };
        report_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            RUN,
            &Report {
                summary: "handback".into(),
                spend_usd: None,
                meter: None,
                tokens: Some(Tokens::Total(1000)),
            },
            None,
            "claude@algedonic.dev",
            "2026-09-18T19:00:00Z".parse().unwrap(),
        )
        .await
        .expect("reports");
        let calls = log.calls.lock().unwrap().clone();
        let packet_write = calls
            .iter()
            .position(|(m, p, _)| m == "PATCH" && p == &format!("/api/jobs/{RUN}/metadata"))
            .expect("the report is on the packet");
        let landed = calls
            .iter()
            .position(|(m, p, b)| {
                m == "PUT"
                    && p == &format!("/api/jobs/{RUN}/steps/run-reported")
                    && b["status"] == "completed"
            })
            .unwrap_or_else(|| panic!("`reported` is completed by the report: {calls:?}"));
        assert!(packet_write < landed, "{calls:?}");
        let summary = calls
            .iter()
            .find(|(m, p, _)| {
                m == "PATCH" && p == &format!("/api/jobs/{RUN}/steps/run-reported/metadata")
            })
            .map(|(_, _, b)| b["summary"].clone())
            .expect("the step carries the agent's own words");
        assert_eq!(summary, "handback");
        let rec = &calls
            .iter()
            .find(|(m, _, _)| m == "POST")
            .expect("the landing rule posted nothing, so the report posts the cost row")
            .2;
        assert_eq!(rec["outcome"], "success", "{rec}");
    }

    /// Before the green, `reported` is pending: the report rides the
    /// packet and the finish is recorded; the step is left for the
    /// green to open. Nothing is written to a step that is not open.
    #[tokio::test]
    async fn a_report_before_the_green_rides_the_packet_and_touches_no_step() {
        let (base, log) = report_stub(run_packet("pending")).await;
        let report = Report {
            summary: "handback".into(),
            spend_usd: None,
            meter: None,
            tokens: Some(Tokens::Total(1000)),
        };
        report_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            RUN,
            &report,
            None,
            "claude@algedonic.dev",
            "2026-09-18T19:00:00Z".parse().unwrap(),
        )
        .await
        .expect("reports");
        let calls = log.calls.lock().unwrap().clone();
        assert!(
            !calls.iter().any(|(m, _, _)| m == "PUT"),
            "no step write: {calls:?}"
        );
        assert!(
            calls
                .iter()
                .any(|(m, p, _)| m == "PATCH" && p.ends_with("/metadata"))
        );
        let rec = &calls
            .iter()
            .find(|(m, _, _)| m == "POST")
            .expect("recorded")
            .2;
        assert_eq!(rec["total_tokens"], 1000);
        assert!(rec.get("input_tokens").is_none());
    }

    /// A run whose login no agents row names: the report is on the
    /// packet and the step, and the refusal names the registration —
    /// the record cannot name a CPU the registry does not hold.
    #[tokio::test]
    async fn a_report_for_an_unregistered_login_is_refused_at_the_record_naming_the_fix() {
        let mut run = run_packet("ready");
        run["metadata"]["agent"] = json!("stranger@example.test");
        let (base, log) = report_stub(run).await;
        let err = report_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            RUN,
            &Report {
                summary: "s".into(),
                spend_usd: None,
                meter: None,
                tokens: None,
            },
            None,
            "claude@algedonic.dev",
            "2026-09-18T19:00:00Z".parse().unwrap(),
        )
        .await
        .expect_err("refused");
        let text = format!("{err:#}");
        assert!(text.contains("stranger@example.test"), "{text}");
        assert!(text.contains("seeds/agents.toml"), "{text}");
        let calls = log.calls.lock().unwrap().clone();
        assert!(
            calls.iter().any(|(m, _, _)| m == "PUT"),
            "the step was still completed"
        );
        assert!(
            !calls.iter().any(|(m, _, _)| m == "POST"),
            "nothing recorded under a CPU nobody registered"
        );
    }

    /// End to end, the operator's case on 2026-09-19: the run was
    /// already recorded from a bare total, and a later report gave the
    /// split. The verb exits NONZERO and says the row is unchanged —
    /// it used to exit 0 and print the held row's price as its own
    /// answer, so the split was dropped in silence (backlog b4fd594e).
    #[tokio::test]
    async fn a_second_report_carrying_a_different_count_exits_nonzero_saying_the_row_stands() {
        let run = run_packet("completed");
        let (base, _log) = serve(move |method, path, target, _body| match (method, path) {
            ("GET", p) if p == format!("/api/jobs/{RUN}") => ("200 OK", run.to_string()),
            ("PATCH", p) if p == format!("/api/jobs/{RUN}/metadata") => {
                ("204 No Content", String::new())
            }
            ("GET", "/api/agents") => (
                "200 OK",
                json!({ "data": [{ "id": "agent-claude", "aliases": ["claude@algedonic.dev"],
                                   "default_model": "opus-5[1m]" }], "total": 1 })
                .to_string(),
            ),
            ("POST", "/api/agent-runs") => (
                "200 OK",
                json!({ "recorded": false, "run": { "run_id": RUN, "usd_micros": 1_575_000,
                                                    "total_tokens": 210_000,
                                                    "recorded_at": "2026-09-19T05:40:33Z" } })
                .to_string(),
            ),
            _ => ("404 Not Found", format!("unstubbed {method} {target}")),
        })
        .await;
        let err = report_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            RUN,
            &Report {
                summary: "handback".into(),
                spend_usd: None,
                meter: None,
                tokens: Some(Tokens::Split {
                    input: 300_000,
                    output: 17_000,
                }),
            },
            None,
            "claude@algedonic.dev",
            "2026-09-19T07:05:00Z".parse().unwrap(),
        )
        .await
        .expect_err("a second report with a different count is refused");
        let text = format!("{err:#}");
        assert!(text.contains("210000 total"), "{text}");
        assert!(text.contains("300000 in / 17000 out"), "{text}");
    }

    // -----------------------------------------------------------------
    // The durable inbox (design 8382bbb2, backlog 923b6571): the verb is
    // handed NO packet, so everything it dispatches it learned from the
    // record.
    // -----------------------------------------------------------------
    mod inbox {
        use super::*;

        // Legacy eligibility fixtures exercise the shared server predicate.
        // Native selection and handoff are tested through the claim RPC above
        // and the actual writer-owned jobs API fixtures.
        const NOT_MY_ROLE: &str = "77777777-0000-4000-8000-000000000007";
        const NOT_MY_MODEL: &str = "88888888-0000-4000-8000-000000000008";
        const HELD: &str = "11111111-0000-4000-8000-000000000001";
        const WAITING: &str = "22222222-0000-4000-8000-000000000002";
        const PINNED: &str = "44444444-0000-4000-8000-000000000004";
        const MINE: &str = "55555555-0000-4000-8000-000000000005";
        const SOL_PINNED: &str = "5a1e0000-0000-4000-8000-0000000000a1";

        fn nominated_packet(id: &str, step: &str, holder: &str) -> Value {
            json!({
                "id": id, "kind": "backlog-item", "title": format!("Nominated to {holder}"),
                "status": "open", "priority": "standard", "opened_on": "2026-10-17",
                "metadata": { "detail": "The dispatcher nominated it." },
                "steps": [
                    { "id": step, "spec_slug": "build", "status": "ready", "title": "Build",
                      "assignee_id": holder, "metadata": agent_metadata() },
                ],
            })
        }

        fn mine_packet() -> Value {
            nominated_packet(MINE, "m-build", "claude@algedonic.dev")
        }

        fn pinned_packet() -> Value {
            json!({
                "id": PINNED, "kind": "backlog-item", "title": "Pinned before the block",
                "status": "open", "priority": "standard", "opened_on": "2026-09-19",
                "metadata": { "detail": "Admitted under a version with no agent block." },
                "steps": [
                    { "id": "p-build", "spec_slug": "build", "status": "ready", "title": "Build",
                      "metadata": { "authority_role": "platform-admin" } },
                ],
            })
        }

        fn agent_metadata() -> Value {
            json!({
                "authority_role": "platform-admin",
                "agent_profile": "builder",
                "agent_model": "opus-5[1m]",
                "agent_budget_usd": 5,
                "agent_effort": "high",
            })
        }

        fn held_packet() -> Value {
            json!({
                "id": HELD, "kind": "backlog-item", "title": "Already being built",
                "status": "open", "priority": "standard", "opened_on": "2026-09-19",
                "metadata": {},
                "steps": [
                    { "id": "h-build", "spec_slug": "build", "status": "active", "title": "Build",
                      "assignee_id": "agent-someone", "metadata": agent_metadata() },
                ],
            })
        }

        fn waiting_packet() -> Value {
            json!({
                "id": WAITING, "kind": "backlog-item", "title": "Waiting for an executor",
                "status": "open", "priority": "standard", "opened_on": "2026-09-19",
                "metadata": { "detail": "The queue is the record." },
                "steps": [
                    { "id": "w-triage", "spec_slug": "triage", "status": "completed",
                      "metadata": {} },
                    { "id": "w-build", "spec_slug": "build", "status": "ready", "title": "Build",
                      "metadata": agent_metadata() },
                ],
            })
        }

        fn unheld_packet(id: &str, step: &str, role: &str, model: &str) -> Value {
            let mut metadata = agent_metadata();
            metadata["authority_role"] = json!(role);
            metadata["agent_model"] = json!(model);
            json!({
                "id": id, "kind": "backlog-item", "title": format!("For {role} on {model}"),
                "status": "open", "priority": "standard", "opened_on": "2026-09-19",
                "metadata": {},
                "steps": [
                    { "id": step, "spec_slug": "build", "status": "ready", "title": "Build",
                      "metadata": metadata },
                ],
            })
        }

        fn not_my_role_packet() -> Value {
            unheld_packet(NOT_MY_ROLE, "r-build", "bookkeeper", "opus-5[1m]")
        }

        fn not_my_model_packet() -> Value {
            unheld_packet(NOT_MY_MODEL, "o-build", "platform-admin", "sol-6")
        }

        fn claude() -> Executor {
            Executor {
                ids: vec!["agent-claude".into(), "claude@algedonic.dev".into()],
                roles: vec!["platform-admin".into()],
                model: Some("opus-5[1m]".into()),
                model_class: Some("opus".into()),
            }
        }

        fn codex() -> Executor {
            Executor {
                ids: vec!["agent-codex".into(), "codex@algedonic.dev".into()],
                roles: vec!["platform-admin".into()],
                model: Some("gpt-6.1-sol".into()),
                model_class: Some("sol".into()),
            }
        }

        fn sol_pinned_packet() -> Value {
            let mut packet = unheld_packet(SOL_PINNED, "s-build", "platform-admin", "opus-5-5");
            packet["workflow_version"] = json!(21);
            packet
        }

        fn v21_row() -> Value {
            json!({
                "kind": "backlog-item", "version": 21,
                "steps": [
                    { "title": "triage", "kind": "task" },
                    { "title": "build", "kind": "task", "executor": "model:opus|sol",
                      "agent": { "profile": "builder", "model": "opus-5-5", "budget_usd": 5,
                                 "effort": "high" } },
                ],
            })
        }

        #[test]
        fn the_executor_filter_reads_role_model_and_assignee() {
            let who = claude();
            let step = |p: &Value| p["steps"][0].clone();
            let settings = |p: &Value| block_on_step(&step(p)).expect("a block");
            let none: Demand = Ok(None);
            assert_eq!(
                who.refusal(&step(&mine_packet()), &settings(&mine_packet()), &none),
                None
            );
            let mut handed = not_my_role_packet();
            handed["steps"][0]["assignee_id"] = json!("claude@algedonic.dev");
            assert_eq!(
                who.refusal(&step(&handed), &settings(&handed), &none),
                None,
                "a step handed to the executor is its own, whatever the role"
            );
            assert!(
                who.refusal(
                    &step(&not_my_model_packet()),
                    &settings(&not_my_model_packet()),
                    &none
                )
                .is_some()
            );
            let person = Executor {
                model: None,
                model_class: None,
                ..claude()
            };
            assert_eq!(
                person.refusal(
                    &step(&not_my_model_packet()),
                    &settings(&not_my_model_packet()),
                    &none
                ),
                None,
                "a caller no agents row names runs no model, as the claim door reads it"
            );
        }

        #[test]
        fn the_model_half_reads_the_pinned_class_not_the_launch_model() {
            use boss_jobs::step_executor::ExecutorDemand;
            let packet = sol_pinned_packet();
            let step = &packet["steps"][0];
            let settings = block_on_step(step).expect("a block");
            let pinned = demand_in_row(step, Some(&v21_row()));
            assert_eq!(
                pinned,
                Ok(Some(ExecutorDemand::Model(vec![
                    "opus".into(),
                    "sol".into()
                ])))
            );
            assert_eq!(
                codex().refusal(step, &settings, &pinned),
                None,
                "model:opus|sol admits a robot of class sol, whatever model the block launches"
            );
            assert_eq!(claude().refusal(step, &settings, &pinned), None);

            let opus_only: Demand = Ok(Some(ExecutorDemand::Model(vec!["opus".into()])));
            let why = codex()
                .refusal(step, &settings, &opus_only)
                .expect("class sol is not opus");
            assert!(
                why.contains("model class opus") && why.contains("sol"),
                "names what was demanded and what was found: {why}"
            );

            assert_eq!(
                demand_in_row(step, None),
                Ok(None),
                "no pinned row in hand declares nothing"
            );
            assert!(
                codex().refusal(step, &settings, &Ok(None)).is_some(),
                "a version that declares no executor keeps the launch-model rule it ran under"
            );
            let person = Executor {
                ids: vec!["emp-david".into()],
                model: None,
                model_class: None,
                ..claude()
            };
            assert!(
                person.refusal(step, &settings, &pinned).is_some(),
                "a model: step is a robot's, as the claim door judges the kind first"
            );
        }

        #[test]
        fn a_waiting_step_is_ready_nobodys_and_carries_the_model() {
            assert_eq!(
                waiting_step(&waiting_packet(), None, None, &claude())
                    .and_then(|s| s["spec_slug"].as_str()),
                Some("build")
            );
            assert!(
                waiting_step(&held_packet(), None, None, &claude()).is_none(),
                "active is not waiting"
            );

            let mut assigned = waiting_packet();
            assigned["steps"][1]["assignee_id"] = json!("agent-someone");
            assert!(
                waiting_step(&assigned, Some(&row_with_block()), None, &claude()).is_none(),
                "ready but held by another is not waiting — the claim would 409"
            );
            assert_eq!(
                waiting_step(&mine_packet(), None, None, &claude())
                    .and_then(|s| s["spec_slug"].as_str()),
                Some("build"),
                "ready and nominated to the caller is the caller's to take"
            );

            let mut no_block = waiting_packet();
            no_block["steps"][1]["metadata"] = json!({ "authority_role": "platform-admin" });
            assert!(
                waiting_step(&no_block, None, None, &claude()).is_none(),
                "no block on the step and no row in hand is not agent work"
            );
        }

        #[test]
        fn a_step_pinned_before_its_block_waits_when_the_active_row_declares_one() {
            let pinned = pinned_packet();
            assert!(waiting_step(&pinned, None, None, &claude()).is_none());
            assert_eq!(
                waiting_step(&pinned, Some(&row_with_block()), None, &claude())
                    .and_then(|s| s["spec_slug"].as_str()),
                Some("build")
            );
        }

        #[test]
        fn a_pinned_step_whose_fields_differ_is_not_waiting() {
            let mut row = row_with_block();
            row["steps"][1]["fields"] = json!([
                { "name": "evidence", "field_type": "text", "required": true },
            ]);
            assert!(waiting_step(&pinned_packet(), Some(&row), None, &claude()).is_none());
        }
    }

    /// THE BOUNDED START, end to end (design e72dc7c9, backlog 40f0436c),
    /// on a packet STRUCTURALLY IDENTICAL to the one that measured the
    /// defect. `NATIVE_*` is the shape of backlog 2710c8fc as retained on
    /// 2026-10-16 (coordinator/2710c8fc-421.json, 968,905 bytes — the parent
    /// of runs f08a8483 and 266f06e8): its 64 job-metadata keys with their
    /// JSON kind and exact value size in UTF-8 bytes, the 836,752-byte Oct 11
    /// observation in its real position, and its 11 steps with their
    /// statuses and every key's size. The VALUES are sanitized filler and
    /// every unprotected key is renamed, so this proves the shape, not the
    /// content: the private original is replayed by the ignored acceptance
    /// test below, in an authorized run, never checked in.
    mod bounded_start {
        use super::*;
        use boss_jobs::execution_inputs as ei;

        const NATIVE_JOB_KEYS: [(&str, bool, usize); 64] = [
            ("annotation_01", false, 1797),
            ("annotation_02", false, 986),
            ("annotation_03", false, 604),
            ("annotation_04", false, 1325),
            ("annotation_05", true, 626),
            ("history_06", true, 1112),
            ("observation_20261011", true, 836752),
            ("history_07", true, 1595),
            ("history_08", true, 750),
            ("history_09", true, 596),
            ("history_10", true, 4816),
            ("history_11", true, 597),
            ("history_12", true, 1815),
            ("history_13", true, 1603),
            ("decided_2026-09-25_draft", false, 754),
            ("decided_2026-10-05_c395e62c", true, 614),
            ("decided_2026_09_25_david", false, 842),
            ("decided_2026_09_25_operator", false, 791),
            ("description", false, 803),
            ("history_14", true, 13045),
            ("annotation_15", false, 258),
            ("input_channel", false, 14),
            ("annotation_16", true, 1351),
            ("annotation_17", true, 1163),
            ("annotation_18", true, 826),
            ("annotation_19", true, 1273),
            ("annotation_20", true, 630),
            ("history_21", true, 2466),
            ("history_22", true, 6496),
            ("history_23", true, 666),
            ("history_24", true, 1744),
            ("history_25", true, 1768),
            ("history_26", true, 1098),
            ("annotation_27", true, 912),
            ("annotation_28", true, 1814),
            ("annotation_29", false, 1581),
            ("annotation_30", true, 364),
            ("annotation_31", true, 7767),
            ("opened_at", false, 35),
            ("history_32", true, 1297),
            ("annotation_33", false, 305),
            ("annotation_34", false, 5865),
            ("annotation_35", false, 821),
            ("annotation_36", true, 576),
            ("annotation_37", false, 1083),
            ("annotation_38", false, 1168),
            ("annotation_39", true, 3203),
            ("annotation_40", false, 1683),
            ("annotation_41", false, 724),
            ("annotation_42", false, 557),
            ("annotation_43", false, 927),
            ("annotation_44", false, 1211),
            ("annotation_45", true, 1214),
            ("history_46", true, 8293),
            ("annotation_47", false, 905),
            ("source", true, 111),
            ("annotation_48", false, 8),
            ("annotation_49", true, 540),
            ("annotation_50", true, 449),
            ("annotation_51", true, 997),
            ("trust_boundary", true, 332),
            ("history_52", true, 551),
            ("history_53", true, 738),
            ("history_54", true, 1371),
        ];

        type Keys = &'static [(&'static str, bool, usize)];
        const NATIVE_STEPS: [(&str, &str, Keys); 11] = [
            (
                "filed",
                "completed",
                &[("trigger_kind", false, 8), ("trigger_name", false, 23)],
            ),
            (
                "triage",
                "completed",
                &[
                    ("agent_budget_usd", true, 3),
                    ("agent_effort", false, 6),
                    ("agent_model", false, 10),
                    ("agent_profile", false, 7),
                    ("agent_run", false, 36),
                    ("audience", true, 25),
                    ("authority_role", false, 14),
                    ("disposition", false, 6),
                    ("evidence", false, 8400),
                    ("procedure", false, 4106),
                ],
            ),
            (
                "measure",
                "skipped",
                &[
                    ("agent_budget_usd", true, 3),
                    ("agent_effort", false, 6),
                    ("agent_model", false, 10),
                    ("agent_profile", false, 7),
                    ("authority_role", false, 14),
                    ("procedure", false, 2521),
                ],
            ),
            (
                "draft-design",
                "completed",
                &[
                    ("agent_budget_usd", true, 3),
                    ("agent_effort", false, 6),
                    ("agent_model", false, 10),
                    ("agent_profile", false, 7),
                    ("agent_run", false, 36),
                    ("audience", true, 25),
                    ("authority_role", false, 14),
                    ("design_id", false, 36),
                    ("procedure", false, 2169),
                ],
            ),
            (
                "design-review",
                "completed",
                &[
                    ("accepted_as_proposed", true, 5),
                    ("answer", false, 216),
                    ("audience", true, 25),
                    ("authority_role", false, 14),
                    ("decided_by", true, 331),
                    ("question", false, 254),
                    ("verdict", false, 8),
                ],
            ),
            (
                "build",
                "active",
                &[
                    ("agent_budget_usd", true, 3),
                    ("agent_effort", false, 4),
                    ("agent_model", false, 10),
                    ("agent_profile", false, 7),
                    ("agent_run", false, 36),
                    ("authority_role", false, 14),
                    ("nomination_requested", true, 250),
                    ("released", true, 347),
                ],
            ),
            (
                "prove-delivery",
                "pending",
                &[
                    ("audience", true, 25),
                    ("authority_role", false, 14),
                    ("procedure", false, 551),
                ],
            ),
            ("duplicate", "pending", &[("outcome_kind", false, 9)]),
            ("stale", "pending", &[("outcome_kind", false, 9)]),
            ("declined", "pending", &[("outcome_kind", false, 7)]),
            ("closed", "pending", &[("outcome_kind", false, 9)]),
        ];

        /// A value of exactly `size` bytes as `value_bytes` counts them: a
        /// string of that many bytes, or a JSON object whose compact form
        /// is that long (each fixture key names its own filler, so no two
        /// values hash alike). Strings end with a marker line so a test can
        /// tell a printed value from a listed one.
        fn filler(name: &str, json: bool, size: usize) -> Value {
            let marker = format!("<{name}>");
            if !json {
                let body = size.saturating_sub(marker.len());
                return Value::String(format!("{}{marker}", "s".repeat(body)));
            }
            // {"m":"<marker>","r":"…"} — 15 bytes of punctuation and keys.
            let overhead = r#"{"m":"","r":""}"#.len() + marker.len();
            let body = size.saturating_sub(overhead);
            json!({ "m": marker, "r": "j".repeat(body) })
        }

        fn native_packet() -> Value {
            let mut md = serde_json::Map::new();
            for (name, json, size) in NATIVE_JOB_KEYS {
                md.insert(name.into(), filler(name, json, size));
            }
            md.insert(
                "trust_boundary".into(),
                json!({ "area": "machine-door", "reason": "r".repeat(280) }),
            );
            let steps: Vec<Value> = NATIVE_STEPS
                .iter()
                .map(|(slug, status, keys)| {
                    let mut m = serde_json::Map::new();
                    for (name, json, size) in keys.iter() {
                        m.insert(
                            (*name).into(),
                            filler(&format!("{slug}.{name}"), *json, *size),
                        );
                    }
                    if *slug == "build" {
                        // The executing step's own block is real data, not
                        // filler: dispatch reads it.
                        for (k, v) in [
                            ("authority_role", json!("platform-admin")),
                            ("agent_profile", json!("builder")),
                            ("agent_model", json!("opus-5[1m]")),
                            ("agent_effort", json!("high")),
                            ("agent_budget_usd", json!(5)),
                        ] {
                            m.insert(k.into(), v);
                        }
                    }
                    let mut step = json!({ "id": format!("s-{slug}"), "spec_slug": slug,
                        "status": status, "title": slug, "metadata": m });
                    if *slug == "build" {
                        // The real build step's predicate reads two steps.
                        step["blocked_by"] = json!(["s-triage", "s-design-review"]);
                    }
                    step
                })
                .collect();
            json!({
                "id": PACKET, "kind": "backlog-item", "workflow_version": 7,
                "title": "The LAN machine door trusts what a caller sends",
                "status": "open", "priority": "urgent", "opened_on": "2026-09-24",
                "metadata": md, "steps": steps,
            })
        }

        /// What an operator holding publish on workflow records through
        /// `boss classify`, built by the door's own rule
        /// (`execution_inputs::entry_for`) over the packet as it stands.
        fn classified(mut packet: Value, names: &[&str]) -> Value {
            for name in names {
                let pointer = ei::Source::Job {
                    key: (*name).into(),
                }
                .pointer();
                let value = ei::resolve(&packet, &pointer).unwrap().clone();
                let req = ei::ClassificationRequest {
                    pointer: Some(pointer),
                    sha256: Some(ei::sha256_hex(&ei::value_bytes(&value))),
                    class: Some("available_historical".into()),
                    purpose: Some("a coordinator observation from an earlier window".into()),
                    reason: Some("superseded by the current repair; retained verbatim".into()),
                };
                let entry = ei::entry_for(&packet, &req, "emp-david", "2026-10-18T00:00:00Z")
                    .unwrap_or_else(|e| panic!("{name}: {}", e.message()));
                let (md, _) = ei::appended(&packet["metadata"], &entry);
                packet["metadata"] = md;
            }
            packet
        }

        fn history_names() -> Vec<&'static str> {
            NATIVE_JOB_KEYS
                .iter()
                .map(|(n, _, _)| *n)
                .filter(|n| n.starts_with("history_") || *n == "observation_20261011")
                .collect()
        }

        fn declaring_row() -> Value {
            let mut row = row_with_block();
            row["metadata"] = json!({ "execution_inputs": { "contract": ei::CONTRACT } });
            row
        }

        /// A jobs API that KEEPS the run it is sent, under the id the body
        /// chose (a bounded dispatch names its run before admission).
        async fn bounded_stub(
            packet: Value,
            row: Value,
        ) -> (String, Log, Arc<Mutex<Option<Value>>>) {
            // Historical prompt values include a run edge: model its
            // terminal record explicitly, rather than use 404 as absence.
            let historical_edge = crate::envelope::steps(&packet)
                .into_iter()
                .find(|s| s["spec_slug"] == "build")
                .and_then(|s| s["metadata"]["agent_run"].as_str())
                .map(str::to_string);
            let run: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
            let held = run.clone();
            let (base, log) = serve(move |method, path, _target, body| {
                let run_id = held
                    .lock()
                    .unwrap()
                    .as_ref()
                    .and_then(|r| r["id"].as_str().map(str::to_string))
                    .unwrap_or_default();
                let on_run = !run_id.is_empty() && path.starts_with(&format!("/api/jobs/{run_id}"));
                match (method, path) {
                    ("GET", "/api/jobs/assignments") => no_urgent_work(),
                    ("GET", p) if historical_edge.as_ref().is_some_and(|edge| p.replace("%3C", "<").replace("%3E", ">") == format!("/api/jobs/{edge}")) => {
                        ("200 OK", json!({ "id": historical_edge, "status": "closed" }).to_string())
                    }
                    ("GET", p) if p == format!("/api/jobs/{PACKET}") => {
                        ("200 OK", packet.to_string())
                    }
                    ("GET", "/api/tenant/edit-level") => (
                        "200 OK",
                        json!({ "edit_level": null, "manifest": "m" }).to_string(),
                    ),
                    ("GET", "/api/jobs") => {
                        ("200 OK", json!({ "data": [], "total": 0 }).to_string())
                    }
                    ("GET", "/api/workflows/backlog-item") => ("200 OK", row.to_string()),
                    ("POST", p) if p.ends_with("/claim") => {
                        ("200 OK", json!({ "status": "active" }).to_string())
                    }
                    ("POST", "/api/jobs") => {
                        let mut filed = body.clone();
                        // A legacy dispatch names no id; the server picks one.
                        if filed.get("id").is_none_or(Value::is_null) {
                            filed["id"] = json!(RUN);
                        }
                        filed["steps"] = json!([
                            { "id": "run-claimed", "spec_slug": "claimed", "status": "completed", "metadata": {} },
                            { "id": "run-briefed", "spec_slug": "briefed", "status": "ready", "metadata": {} },
                            { "id": "run-building", "spec_slug": "building", "status": "pending",
                              "metadata": { "worker_start_expectation": { "schema": 1, "minutes": 15 } } },
                        ]);
                        let id = filed["id"].clone();
                        *held.lock().unwrap() = Some(filed);
                        ("201 Created", json!({ "id": id }).to_string())
                    }
                    ("GET", p) if on_run && p == format!("/api/jobs/{run_id}") => (
                        "200 OK",
                        held.lock().unwrap().clone().unwrap_or(Value::Null).to_string(),
                    ),
                    ("PATCH", p) if on_run && p.contains("/steps/") => {
                        stub_merge(&held, &run_id, p, body);
                        ("204 No Content", String::new())
                    }
                    ("PUT", p) if on_run && p.contains("/steps/") => {
                        kept_placement(&held, &run_id, method, p, body)
                            .unwrap_or_else(|| run_step_put(body))
                    }
                    ("GET", "/api/agents") => ("200 OK", live_agents().to_string()),
                    ("PATCH", p) if p.starts_with(&format!("/api/jobs/{PACKET}/steps/")) => {
                        ("204 No Content", String::new())
                    }
                    _ => ("404 Not Found", format!("unstubbed {method} {path}")),
                }
            })
            .await;
            (base, log, run)
        }

        async fn dispatch_bounded(base: &str, content: &str) -> Result<Dispatched> {
            dispatch_to_with_content(
                &crate::sor_client::machine_client().unwrap(),
                base,
                &repo(),
                PACKET,
                None,
                None,
                &Overrides::default(),
                false,
                None,
                "claude@algedonic.dev",
                "emp-david",
                "boss-dev-0",
                BriefSource::Rendered,
                None,
                Some(content),
                crate::review_verdict::forge_sha,
            )
            .await
        }

        fn filed(log: &Log) -> Option<Value> {
            log.calls
                .lock()
                .unwrap()
                .iter()
                .find(|(m, p, _)| m == "POST" && p == "/api/jobs")
                .map(|c| c.2.clone())
        }

        #[tokio::test]
        async fn a_bounded_start_lists_its_complete_classification_record_as_mandatory() {
            let packet = classified(native_packet(), &history_names());
            let (base, log, _) = bounded_stub(packet.clone(), declaring_row()).await;
            let content = crate::attach::tests::store().await;
            let dispatched = dispatch_bounded(&base, &content).await.unwrap();
            let filed = filed(&log).unwrap();
            let record = filed["metadata"]["execution_inputs"]["manifest"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["pointer"] == "/metadata/input_classifications")
                .expect("the complete audit record must be a named original");
            assert_eq!(record["class"], "mandatory_original");
            let (original, account) = crate::start_inputs::original_at(
                &crate::sor_client::machine_client().unwrap(),
                &base,
                &content,
                "agent-claude-b",
                &dispatched.run_id,
                &crate::start_inputs::Which::Entry(record["n"].as_u64().unwrap()),
            )
            .await
            .unwrap();
            assert_eq!(
                original.as_bytes(),
                ei::value_bytes(&packet["metadata"][ei::CLASSIFICATIONS_KEY]).as_slice()
            );
            assert!(account.contains("matches the run's manifest"));
        }

        #[tokio::test]
        async fn an_unhanded_bounded_record_refusal_does_not_prescribe_manual_cleanup() {
            let err = super::super::bind_bounded_start(
                &|_, _, _| async { Ok(None) },
                RUN,
                &json!({"metadata": {}}),
                "expected start",
                &json!({}),
            )
            .await
            .unwrap_err()
            .to_string();
            assert!(!err.contains("finish or cancel this run"), "{err}");
            assert!(err.contains("unhanded-run cleanup"), "{err}");
        }

        /// THE ACCEPTANCE THE DESIGN ASKS FOR, on the native shape: the
        /// START is bounded and complete, the large observation is
        /// conserved and retrievable byte for byte, and the receipt the run
        /// asks for names this START and this manifest.
        #[tokio::test]
        async fn the_native_shaped_packet_yields_a_bounded_complete_start_and_conserves_everything()
        {
            let packet = classified(native_packet(), &history_names());
            let (base, log, run) = bounded_stub(packet.clone(), declaring_row()).await;
            let content = crate::attach::tests::store().await;
            let dispatched = dispatch_bounded(&base, &content).await.expect("dispatches");
            let start = &dispatched.prompt;

            assert!(
                start.contains("--started --local-root \"$PWD\""),
                "worktree bounded START must bind its source worker: {start}"
            );

            assert!(
                start.len() <= ei::START_BYTES,
                "the bounded START is {} bytes",
                start.len()
            );
            // Every required current input, printed: the item's scope, its
            // decisions, the trust boundary, what the build's predicate
            // reads (triage and design-review), the step's own block, and
            // the annotations nobody classified.
            for marker in [
                "<description>",
                "<decided_2026-09-25_draft>",
                "<decided_2026_09_25_operator>",
                "<triage.evidence>",
                "<triage.procedure>",
                "<design-review.answer>",
                "<annotation_34>",
                "machine-door",
            ] {
                assert!(start.contains(marker), "required {marker} is printed");
            }
            for name in history_names() {
                assert!(
                    !start.contains(&format!("<{name}>")),
                    "{name} is listed, not printed"
                );
            }
            // Rules and own-run precede the inventory of originals.
            let run_id = dispatched.run_id.clone();
            let rules = start.find("# Builder rules").expect("the rules");
            let own = start.find("== THE RUN ==").expect("the own-run section");
            let originals = start.find("== THE ORIGINALS").expect("the manifest");
            assert!(rules < own && own < originals, "rules, run, then originals");
            assert!(start.contains(&format!("boss dispatch {run_id} --original 1")));
            assert!(start.contains("NOT claimed read"));

            // The run records exactly the START and its manifest.
            let filed = filed(&log).expect("the run is filed");
            assert_eq!(filed["id"], json!(run_id));
            assert_eq!(filed["metadata"]["brief"], json!(start));
            let record = &filed["metadata"]["execution_inputs"];
            let manifest = record["manifest"].as_array().unwrap();
            assert_eq!(
                manifest.len(),
                history_names().len() + 1,
                "history plus its mandatory classification record"
            );
            assert_eq!(
                record["workflow"],
                json!({"kind": "backlog-item", "version": 7})
            );

            // Its building step asks for the schema-3 receipt naming both.
            let stored = run.lock().unwrap().clone().unwrap();
            let expectation = &stored["steps"][2]["metadata"]["worker_start_expectation"];
            assert!(ei::start_expectation_valid(expectation), "{expectation}");
            assert_eq!(
                expectation["start_sha256"],
                json!(ei::sha256_hex(start.as_bytes()))
            );
            assert_eq!(expectation["manifest_sha256"], record["manifest_sha256"]);

            // Conservation: the large observation, the whole snapshot and
            // the complete legacy brief all read back verified.
            let http = crate::sor_client::machine_client().unwrap();
            let big = manifest
                .iter()
                .find(|e| e["pointer"] == "/metadata/observation_20261011")
                .expect("the observation is listed");
            assert_eq!(big["size_bytes"], 836752);
            let n = big["n"].as_u64().unwrap();
            let (text, account) = crate::start_inputs::original_at(
                &http,
                &base,
                &content,
                "agent-claude-b",
                &run_id,
                &crate::start_inputs::Which::Entry(n),
            )
            .await
            .unwrap();
            assert_eq!(
                text.as_bytes(),
                ei::value_bytes(&packet["metadata"]["observation_20261011"]).as_slice()
            );
            assert!(account.contains("matches the run's manifest"), "{account}");
            let (snapshot, _) = crate::start_inputs::original_at(
                &http,
                &base,
                &content,
                "agent-claude-b",
                &run_id,
                &crate::start_inputs::Which::Snapshot,
            )
            .await
            .unwrap();
            assert_eq!(snapshot, packet.to_string(), "the GET's bytes, as answered");
            let (legacy, _) = crate::start_inputs::original_at(
                &http,
                &base,
                &content,
                "agent-claude-b",
                &run_id,
                &crate::start_inputs::Which::Legacy,
            )
            .await
            .unwrap();
            assert!(
                legacy.len() > 900_000,
                "the whole legacy brief: {}",
                legacy.len()
            );
            assert!(legacy.contains("<observation_20261011>"));
            assert!(legacy.contains("== THE PACKET — verbatim from the system of record"));
        }

        /// THE HEADROOM A RULE'S AUTHOR READS BEFORE THE GATE (backlog
        /// f99ef3bb). On 2026-11-16 a 571-byte builder rule took the START
        /// above to 131,184 bytes, over its 131,072-byte bound, and its
        /// author learned it from three red tests at gate 2c48eda4's test
        /// step, after a full build: the pre-flight rendered no START. It
        /// runs the src/ tests that READ a changed file by literal (gate.sh
        /// `reader_tests`, 136d6b5b), and the renderer reads the profile
        /// documents through a const, which ties no test to them. This
        /// test reads builder-rules.md by name, so `--lint` runs it when
        /// that file changes; over the bound, the admission's own refusal
        /// names the START's bytes, its signed headroom and what fills it
        /// by heading (`start_inputs::bound_refusal`). The boss-testing pin
        /// a_rules_change_runs_the_bounded_start_check_in_the_preflight
        /// holds it in the gate's reader map. It fails only on the existing
        /// bound: no new threshold (design cc50af09).
        #[tokio::test]
        async fn a_builder_rules_change_reads_its_bounded_start_headroom_before_the_gate() {
            let rules = std::fs::read(
                boss_testing::repo_root().join("infra/platform/documents/builder-rules.md"),
            )
            .expect("the builder profile's rules document is authored")
            .len();
            let packet = classified(native_packet(), &history_names());
            let (base, _, _) = bounded_stub(packet, declaring_row()).await;
            let content = crate::attach::tests::store().await;
            let start = match dispatch_bounded(&base, &content).await {
                Ok(d) => d.prompt,
                Err(e) => panic!(
                    "the native-shaped builder START no longer fits its bound, so a live \
                     dispatch of a packet this shape is REFUSED. builder-rules.md is {rules} \
                     bytes of source. Growth here is a missing structure, not a trim and not \
                     a higher bound (backlog f99ef3bb, design cc50af09). The refusal:\n{e:#}"
                ),
            };
            assert!(
                start.contains("== THE RULES — profile `builder`"),
                "the START this measures carries the builder rules"
            );
            assert!(start.len() <= ei::START_BYTES, "{} bytes", start.len());
        }

        /// UNCLASSIFIED IS REQUIRED, AND REQUIRED IS NEVER CLIPPED: the
        /// same packet with nothing classified is refused before anything
        /// is filed, naming the observation and its exact size.
        #[tokio::test]
        async fn an_unclassified_native_packet_is_refused_naming_what_is_too_large() {
            let (base, log, _) = bounded_stub(native_packet(), declaring_row()).await;
            let content = crate::attach::tests::store().await;
            let err = format!("{:#}", dispatch_bounded(&base, &content).await.unwrap_err());
            assert!(err.contains("refusing rather than clipping"), "{err}");
            assert!(
                err.contains("/metadata/observation_20261011 — 836752 bytes"),
                "{err}"
            );
            // ...and its signed headroom and what fills it by heading, so a
            // START pushed over by its rules says so too (f99ef3bb).
            assert!(err.contains("headroom -"), "{err}");
            assert!(
                err.contains(" bytes  == THE RULES — profile `builder`"),
                "{err}"
            );
            // The claim is answered by the caller now (883936f1): handed
            // back, or left as found and said — this stub's packet keeps
            // no claim, so it reads back ready and is left as found.
            assert!(err.contains("no run was filed"), "{err}");
            assert!(filed(&log).is_none(), "no run admitted");
        }

        /// A classification binds the VALUE: after the value changes it is
        /// not applied, the value is printed in full again, and the START
        /// says which classification stopped applying.
        #[tokio::test]
        async fn a_changed_value_is_printed_again_and_its_classification_named() {
            let mut packet = classified(native_packet(), &history_names());
            packet["metadata"]["history_08"]["r"] = json!("changed after it was classified");
            let (base, _, _) = bounded_stub(packet, declaring_row()).await;
            let content = crate::attach::tests::store().await;
            let start = dispatch_bounded(&base, &content).await.unwrap().prompt;
            assert!(start.contains("<history_08>"), "printed again");
            assert!(start.contains("CLASSIFICATIONS NOT APPLIED"), "said");
            assert!(start.contains("/metadata/history_08 is not applied"));
        }

        /// A malformed declaration on the pinned row refuses; it never
        /// becomes a quiet legacy START or a bounded one that hides
        /// anything.
        #[tokio::test]
        async fn a_malformed_declaration_refuses_before_any_run() {
            let mut row = declaring_row();
            row["metadata"]["execution_inputs"]["selectors"] = json!([{ "pointer": "/title",
                "class": "available_historical", "purpose": "p" }]);
            let (base, log, _) = bounded_stub(native_packet(), row).await;
            let content = crate::attach::tests::store().await;
            let err = format!("{:#}", dispatch_bounded(&base, &content).await.unwrap_err());
            assert!(err.contains("not a classifiable pointer"), "{err}");
            assert!(filed(&log).is_none());
        }

        /// A row that declares nothing keeps the legacy whole START, byte
        /// for byte the renderer's: no snapshot, no manifest, no schema 3.
        #[tokio::test]
        async fn an_undeclaring_row_keeps_the_legacy_whole_start() {
            let packet = classified(native_packet(), &history_names());
            let (base, log, run) = bounded_stub(packet, row_with_block()).await;
            let content = crate::attach::tests::store().await;
            let dispatched = dispatch_bounded(&base, &content).await.unwrap();
            assert!(dispatched.prompt.contains("<observation_20261011>"));
            assert!(!dispatched.prompt.contains("== THE ORIGINALS"));
            let filed = filed(&log).unwrap();
            assert!(filed["metadata"].get("execution_inputs").is_none());
            let stored = run.lock().unwrap().clone().unwrap();
            assert_eq!(
                stored["steps"][2]["metadata"]["worker_start_expectation"]["schema"],
                1
            );
        }

        /// THE PRIVATE ACCEPTANCE (design e72dc7c9): the ACTUAL retained
        /// 2710c8fc packet — the parent whose dispatches measured 999,176
        /// (f08a8483) and 1,000,373 (266f06e8) byte briefs — replayed
        /// through the same renderer. Ignored in CI because the original is
        /// private; run it in an authorized session with
        /// `BOSS_START_ACCEPTANCE_PACKET=<path to the retained JSON>`. It
        /// FAILS without the variable: an acceptance that silently passes
        /// when its evidence is absent is not one. The classification below
        /// is this acceptance's own operator act over that packet's
        /// historical coordinator observations, never code that knows them.
        #[tokio::test]
        #[ignore = "replays a private native original; set BOSS_START_ACCEPTANCE_PACKET"]
        async fn the_actual_native_packet_replays_bounded_and_conserved() {
            let path = std::env::var("BOSS_START_ACCEPTANCE_PACKET")
                .expect("BOSS_START_ACCEPTANCE_PACKET names the retained native packet");
            let raw: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            let mut packet = raw.get("data").cloned().unwrap_or(raw);
            let real_id = packet["id"].clone();
            packet["id"] = json!(PACKET);
            for step in packet["steps"].as_array_mut().unwrap() {
                if step["status"] == "active" {
                    step["metadata"]["agent_profile"] = json!("builder");
                }
            }
            let historical: Vec<String> = packet["metadata"]
                .as_object()
                .unwrap()
                .keys()
                .filter(|k| {
                    k.starts_with("coordinator_")
                        || k.starts_with("lan_window_recheck_")
                        || k.starts_with("urgent_capacity_coverage_")
                        || k.starts_with("session_lan_window_")
                        || k.starts_with("overnight_coordination_")
                        || k.starts_with("finish_ledger_")
                })
                .cloned()
                .collect();
            let names: Vec<&str> = historical.iter().map(String::as_str).collect();
            let packet = classified(packet, &names);
            packet["workflow_version"].as_i64().expect("pinned");
            let mut row = declaring_row();
            row["version"] = packet["workflow_version"].clone();
            let (base, _, _) = bounded_stub(packet.clone(), row).await;
            let content = crate::attach::tests::store().await;
            let dispatched = dispatch_bounded(&base, &content).await.expect("dispatches");
            let legacy = crate::brief::render_with(
                &repo(),
                Some(&packet),
                None,
                "builder",
                None,
                None,
                None,
                None,
            )
            .unwrap();
            println!(
                "acceptance: packet {real_id}, {} historical values classified; legacy brief {} \
                 bytes; bounded START {} bytes (bound {})",
                names.len(),
                legacy.len(),
                dispatched.prompt.len(),
                ei::START_BYTES
            );
            assert!(dispatched.prompt.len() <= ei::START_BYTES);
            assert!(legacy.len() > 900_000);
        }
    }
}
