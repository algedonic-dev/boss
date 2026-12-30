//! Static validation for `WorkflowSpec` rows — the **viability lint**.
//!
//! A Workflow is a program written in the StepType alphabet; its step
//! DAG is implicit in the steps' `ready_when` predicates. The lint
//! proves the program is well-formed before it can run:
//!
//! - **Phase 0 — metadata shapes.** Every value in a step's
//!   `metadata_defaults` matches its StepType field's declared type
//!   (catches a not-in-enum value like `channel = "in-person"` at
//!   author time instead of mid-run), and every step-authored field
//!   declares a type the validator can run — a builtin or a `|` enum
//!   (fcae2bfa: a single-token `green` accepted any value).
//! - **Phase 1 — structural.** At least one trigger (`ready_when =
//!   "true"`), at least one terminal, every `steps.<slug>` reference
//!   resolves, the dependency graph is acyclic, and every leaf is a
//!   declared terminal.
//! - **Phase 2 — reachability.** Every step is reachable forward from
//!   some trigger and backward from some terminal — no dead code.
//! - **Phase 4 — a sign-off cannot arrive blind.** A `sign-off` step
//!   asks a PERSON to approve something, and the UI renders the step
//!   the reader is on — so a sign-off whose context is nowhere is an
//!   empty screen with an Approve button. Either the step declares its
//!   own required fields or a procedure, or some step it depends on
//!   REQUIRES a field, which is what guarantees the context exists
//!   before the packet can reach a human.
//! - **Phase 3 — fork coverage.** Where a step is a fork point (≥2
//!   successors discriminate on its outcome), every value of the
//!   discriminating enum is handled by some successor, or a wildcard
//!   fallback covers the open-ended case.
//! - **Phase 6 — a terminal cannot fire on create.** A terminal gated
//!   on a job-metadata MARKER must read false while that marker is
//!   absent — otherwise the dispatcher's complete-on-ready rule closes
//!   the Job at that outcome the instant it opens. Catches the
//!   `job.metadata.x != ""` / `NOT job.metadata.x` footgun over an
//!   `Absent` field that auto-superseded `incident-post-mortem` packets
//!   on create (cb9661fe).
//! - **Phase 7 — a step declares its audience once.** An `audience`
//!   beside a disagreeing legacy `authority_role` is two answers to
//!   "who is this for"; an audience shape nothing derives a selector
//!   from yet (`department`, until f5ebd2e1 car 2) would publish a step
//!   no queue holds. Both refused, naming the step. And at a door that
//!   holds the station roster ([`gate_active_at`]), a `station` audience
//!   naming no active station, and an `owner` that is no active standing
//!   station, are refused too — the same orphan by another spelling
//!   (backlog e9bb77b3) — and so is a step whose `at` names no active
//!   station or one outside that owner's subtree (backlog baac0b65).
//! - **Phase 8 — an agent block is runnable, and an agent-workable
//!   step has one.** `agent = { … }` names a model the rate card
//!   prices (else a run of it could not be costed) and a positive
//!   budget. And the block and `metadata_defaults.human_only` are held
//!   equal in BOTH directions: a block on a `human_only = true` step is
//!   two answers to "who executes this", and a step declaring
//!   `human_only = false` with no block claims agent-workability the
//!   dispatch door cannot honour. Refused naming the step and, for the
//!   model, the models it could have named.
//! - **Phase 9 — a declared writer is one the server can resolve.** A
//!   field's `writer` is satisfied only by a credential a server door
//!   resolved (design f623e425), so a writer no door resolves — a typo,
//!   an empty string, a principal whose door is not mounted yet — would
//!   lock the key against every caller and wedge a required one's
//!   completion. Refused naming the field and the resolvable principals
//!   (backlog 6c9183de, review S4). And a step never defaults a key it
//!   reserves: the default is the protocol writing it, at admission and
//!   into a step a re-pin inserts (review S1). A step `executor` naming a
//!   KIND (`role:`, `model:`, `equipment:` — factory taxonomy M3) is no
//!   principal: only its shape is judged here, and whether a registry
//!   declares it is `pools::validate_step_declarations`'.
//!
//! Runs at author time (`POST /api/workflows/_validate`), publish
//! time (every registry path that can set a row ACTIVE — see
//! [`gate_active`]), and boot time (`workflow_quarantine`).
//! One definition, four call sites: the author-time dry run and the
//! publish gate cannot disagree about what "viable" means, which is
//! exactly how the 2026-08-13 outage happened — `_validate` could
//! name the problem the whole time, and publish never asked it.

use crate::registry::{StepSpec, WorkflowSpec, predicate_refs_job_metadata, predicate_step_refs};
use crate::stations::StationSpec;
use crate::step_registry::{StepRegistry, field_type_problem, validate_field_type};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// Is `step`'s declared eligibility one the doors judge? Two shapes, each
/// on a car (design efb0e44d D1): a review held by the reviewer profile
/// declaring `not-latest-editor` alone; and the release step declaring
/// `not-latest-editor` and `not-the-reviewer` together (D4), so a
/// release never admits a seat a review would refuse.
fn eligibility_has_a_judge(spec: &WorkflowSpec, step: &StepSpec) -> bool {
    use crate::eligibility::Predicate::{NotLatestEditor, NotTheReviewer};
    if spec.kind != crate::regions::CAR_KIND {
        return false;
    }
    match step.eligibility.as_slice() {
        [NotLatestEditor] => {
            matches!(step.title.as_str(), "review" | "landed-review")
                && step
                    .agent
                    .as_ref()
                    .is_some_and(|agent| agent.profile == crate::eligibility::REVIEWER)
        }
        [NotLatestEditor, NotTheReviewer] | [NotTheReviewer, NotLatestEditor] => {
            step.title == crate::eligibility::RELEASE_STEP
        }
        _ => false,
    }
}

/// One viability failure. `step` is the offending step slug (empty
/// for whole-Workflow structural failures).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowLintError {
    pub workflow: String,
    pub step: String,
    pub reason: String,
}

impl std::fmt::Display for WorkflowLintError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.step.is_empty() {
            write!(f, "[{}] {}", self.workflow, self.reason)
        } else {
            write!(
                f,
                "[{}] step `{}`: {}",
                self.workflow, self.step, self.reason
            )
        }
    }
}

/// Validate a single WorkflowSpec. Returns every violation found; an
/// empty Vec means the Workflow is viable.
///
/// STATION-BLIND: with no roster in hand, whether a named station exists
/// is not judged here — the seed loader and the boot quarantine read a
/// spec before any station row is seeded. Every publish door judges it,
/// through [`gate_active_at`].
pub fn validate_workflow(spec: &WorkflowSpec, registry: &StepRegistry) -> Vec<WorkflowLintError> {
    validate_workflow_against(spec, registry, None, DeclarationCheck::Prospective)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeclarationCheck {
    Historical,
    Prospective,
}

fn validate_workflow_against(
    spec: &WorkflowSpec,
    registry: &StepRegistry,
    stations: Option<&[StationSpec]>,
    declaration_check: DeclarationCheck,
) -> Vec<WorkflowLintError> {
    let mut errs = Vec::new();
    // The same inert reader serves authoring and every publication door.
    // A declaration supplies structure, never permission to execute it.
    if let Err(why) = crate::packet_translation::declaration::read(spec, registry) {
        errs.push(err(spec, "", why));
    }
    check_station_return_contract(spec, declaration_check, &mut errs);
    if declaration_check == DeclarationCheck::Prospective {
        check_admission_tag_requirements(spec, &mut errs);
        check_duplicate_fold(spec, &mut errs);
    }
    // Phase 0 — metadata default value shapes.
    for step in &spec.steps {
        check_field_types_are_known(spec, step, &mut errs);
        let parent_route_wait = crate::station_returns::HELD_FOR_PARENT_ROUTE;
        if step.metadata_defaults.get(parent_route_wait).is_some() {
            errs.push(err(
                spec,
                &step.title,
                format!(
                    "{parent_route_wait} is written by the station return transaction and cannot be a metadata default"
                ),
            ));
        }
        if let Err(why) = crate::admission_record::declared(step) {
            errs.push(err(spec, &step.title, why));
        }
        if let Err(why) = crate::admission_record::stated(spec, step) {
            errs.push(err(spec, &step.title, why));
        }
        if step
            .metadata_defaults
            .get(crate::eligibility::WORKFLOW_KEY)
            .is_some()
        {
            errs.push(err(
                spec,
                &step.title,
                "eligibility must be authored on the step, not in metadata_defaults",
            ));
        }
        if !step.eligibility.is_empty() && !eligibility_has_a_judge(spec, step) {
            errs.push(err(spec, &step.title, "eligibility currently supports one not-latest-editor predicate on a car review with the reviewer profile, or not-latest-editor with not-the-reviewer on a car's release step"));
        }
        if let Some(bill) = &step.resources
            && let Err(why) = bill.validate()
        {
            errs.push(err(spec, &step.title, why));
        }
        check_metadata_defaults_values(spec, step, registry, &mut errs);
        check_item_keys_name_an_array(spec, step, &mut errs);
        check_covers_names_an_array_on_the_same_step(spec, step, &mut errs);
        check_optional_when_names_a_sibling_enum(spec, step, &mut errs);
        if crate::human_only::declared(&step.metadata_defaults)
            && let Err(why) =
                crate::human_presentation::HumanPresentation::read(&step.metadata_defaults)
        {
            errs.push(err(spec, &step.title, why));
        }
    }
    // Phases 1–3 — viability of the predicate graph.
    check_viability(spec, registry, &mut errs);
    // Phase 4 — a human decision point must arrive with its context.
    // Platform workflows only; see the function's note.
    if spec.category == "platform" {
        check_sign_offs_are_not_blind(spec, registry, &mut errs);
    }
    // Phase 5 — a human decision point must leave a record.
    check_decisions_leave_a_record(spec, registry, &mut errs);
    // Phase 6 — a job-metadata-gated terminal must hold on create.
    check_terminals_hold_on_create(spec, &mut errs);
    // Phase 7 — a step declares its audience once, and a station the
    // row names is one that exists.
    for step in &spec.steps {
        check_audience_is_declared_once(spec, step, stations, &mut errs);
    }
    if let Some(stations) = stations {
        check_owner_is_a_standing_station(spec, stations, &mut errs);
        check_steps_stand_in_the_owners_subtree(spec, stations, &mut errs);
    }
    // Phase 8 — an agent block is runnable.
    for step in &spec.steps {
        check_agent_block_is_runnable(spec, step, &mut errs);
    }
    // Phase 9 — a declared writer is one a credential door resolves.
    for step in &spec.steps {
        check_writers_are_resolvable(
            spec,
            step,
            crate::field_writer::RESOLVABLE_PRINCIPALS,
            &mut errs,
        );
    }
    // Phase 10 — a presence step declares what its passkey signs.
    for step in &spec.steps {
        check_presence_steps_declare_what_they_sign(spec, step, registry, &mut errs);
    }
    errs
}

/// Phase 8: a step's `agent` block can actually be run, and a step that
/// says an agent may run it has one (design c87fb59b car 1, backlog
/// 028891cf; the second half backlog bf7cebc2).
///
/// The block's shape is serde's to refuse (every key required, effort a
/// closed set); this is the part a parse cannot know. The model must be
/// one `agent_rate_card` prices — the card is the registry of models
/// the system can cost, and a run on a model it does not name is
/// recorded unpriced, which is exactly the "component answering
/// instead of erroring" that table's comment refuses — so the refusal
/// names every model it does price. The budget must be positive: zero
/// would read as "free" the same way.
///
/// THE BLOCK AND `human_only` ARE ONE FACT SPELLED TWICE, so this holds
/// them equal in both directions — the §9a shape, and both readings are
/// incoherent on their own:
///
/// - **A block on `human_only = true`** carries two answers to "who
///   executes this", the same defect Phase 7 refuses for audiences.
/// - **`human_only = false` with no block** claims an agent may do the
///   step and funds no agent, so `boss dispatch` refuses it — nothing
///   says which model, at what effort, under what spend. Found the
///   expensive way on 2026-09-19: 47 page-audit packets sat
///   undispatchable because the kind declared four steps agent-workable
///   and carried zero blocks, and the only thing that noticed was
///   somebody trying the door.
///
/// ONLY AN EXPLICIT `false` IS THE CLAIM. Silence is not, which is why
/// this reads `human_only::declaration` rather than `declared` — the
/// bundle's steps overwhelmingly say nothing here, and demanding a
/// block of every one of them would make this a lint nobody could
/// introduce.
fn check_agent_block_is_runnable(
    spec: &WorkflowSpec,
    step: &StepSpec,
    errs: &mut Vec<WorkflowLintError>,
) {
    let declaration = crate::human_only::declaration(&step.metadata_defaults);
    let Some(agent) = &step.agent else {
        if declaration == Some(false) {
            errs.push(err(
                spec,
                &step.title,
                "declares `human_only = false` — an agent may run this step — and no `agent` \
                 block, so nothing says which model, at what effort, under what spend, and \
                 `boss dispatch` refuses it; add `agent = { profile = \"builder\", model = \
                 \"opus-5-5\", budget_usd = 5, effort = \"high\" }` to the step, or drop the \
                 `human_only = false` default if a person does this one",
            ));
        }
        return;
    };
    if let Some(why) = crate::agent_spec::refusal(agent) {
        errs.push(err(spec, &step.title, why));
    }
    if declaration == Some(true) {
        errs.push(err(
            spec,
            &step.title,
            "declares an `agent` block on a `human_only` step — two answers to who executes              it; drop the block or the human_only default",
        ));
    }
}

/// Phase 7: a step declares its audience ONCE, and in a shape a reader
/// derives from (design f5ebd2e1, backlog 67a58840).
///
/// Two refusals, both about the same defect the design ends — a step
/// whose audience is stated implicitly, more than once, in keys nothing
/// reconciles:
///
/// - **Declared twice, disagreeing.** `audience = { role = "x" }` beside
///   `authority_role = "y"`. The legacy key is the PROJECTION of the
///   audience (the seed loader writes it from `selectors_for`), so the
///   two agreeing is the expected state of every migrated protocol and
///   is not refused; disagreeing means the row carries two answers to
///   "who is this for" and every reader picks one without saying so.
///   An `individual` or `station` audience derives no role, so a
///   legacy role beside either is a second declaration too.
/// - **Declared in a shape nothing reads.** `selectors_for` derives no
///   key from a `department` until car 2 lands department-as-Class on
///   the station registry. Admitting it would publish a step no queue
///   will ever hold — precisely the orphan this design exists to make
///   impossible — so it is refused, naming the car that lifts it.
/// - **Declared for nobody.** `audience = { individual = "" }` names no
///   actor, so nothing is derived from it (439ad3ed).
/// - **Declared at a station that does not exist** — judged only when
///   the caller holds the active station rows (`stations` is `Some`;
///   [`gate_active_at`]). `selectors_for` maps ANY station name to a
///   selector, so the shape test above never fires for one; but a tree
///   queue holds the step only where that name is inside its subtree
///   (`station_queue::addressed_here`), and a name no row carries is
///   inside none, the root's included. Found by tenant run ad88fe8f
///   (2026-11-13): four steps declaring `{ station = "marketing" }`
///   passed `boss tenant check` with no marketing station anywhere, and
///   would have published steps no queue holds and `boss dispatch
///   --next` never reaches (backlog e9bb77b3). A station matches by
///   `name` or by tree `id`, the two spellings `addressed_here` reads.
fn check_audience_is_declared_once(
    spec: &WorkflowSpec,
    step: &StepSpec,
    stations: Option<&[StationSpec]>,
    errs: &mut Vec<WorkflowLintError>,
) {
    let Some(audience) = &step.audience else {
        return;
    };
    if let (crate::audience::Audience::Station(name), Some(stations)) = (audience, stations)
        && !stations.iter().any(|s| {
            s.status == crate::registry::WorkflowStatus::Active
                && (s.name == *name || s.id.as_deref() == Some(name.as_str()))
        })
    {
        errs.push(err(
            spec,
            &step.title,
            format!(
                "declares `audience = {{ station = \"{name}\" }}` and no active station is \
                 named `{name}` — published, the step would sit in no queue: no station's \
                 subtree holds it and it has no assignee. Declare the station first, or name \
                 one that exists."
            ),
        ));
    }
    let derived = crate::audience::selectors_for(audience);
    // Bound to a packet field (`{metadata.decider}`, backlog 65396fb4):
    // the row names no one on purpose, and admission refuses a packet
    // whose field names no one, so the step is never born unheld.
    if audience.bound_field().is_some() {
        return;
    }
    if derived.is_empty() && matches!(audience, crate::audience::Audience::Individual(_)) {
        errs.push(err(
            spec,
            &step.title,
            "declares an `individual` audience that names nobody (a blank id) — the step would \
             be born held by no one. Name the actor's id, or declare a `role` or `station`."
                .to_string(),
        ));
        return;
    }
    if derived.is_empty() {
        errs.push(WorkflowLintError {
            workflow: spec.kind.clone(),
            step: step.title.clone(),
            reason: format!(
                "declares an audience of shape `{}` that no reader derives a selector from yet \
                 (design f5ebd2e1 car 2, department-is-data) — publishing it would admit a step \
                 no queue holds. Declare a `role`, `individual` or `station` audience until \
                 that car lands.",
                audience.shape()
            ),
        });
        return;
    }
    if let Some(legacy) = &step.authority_role
        && derived.authority_role.as_deref() != Some(legacy.as_str())
    {
        errs.push(WorkflowLintError {
            workflow: spec.kind.clone(),
            step: step.title.clone(),
            reason: format!(
                "declares its audience twice: `audience` derives authority {} and \
                 `authority_role` says `{legacy}`. One declaration answers who a step is \
                 for; drop `authority_role` (it is written as the projection of the \
                 audience) or make them agree.",
                derived
                    .authority_role
                    .as_deref()
                    .map(|r| format!("`{r}`"))
                    .unwrap_or_else(|| "none".into())
            ),
        });
    }
}

/// Phase 7, the protocol's half: an `owner` the row names is an active
/// standing station of the tree. The judgement is
/// [`crate::station_tree::validate_protocol_owners`]' — one definition,
/// which until backlog e9bb77b3 only a test over the platform bundle
/// called, so no door asked it.
///
/// Only a row that NAMES an owner is judged. The same function refuses
/// a row naming none, and that half is the platform bundle's pin
/// (`every_platform_protocol_names_a_standing_owner_station`), not a
/// door's: every tenant row and every fixture written before T6 names
/// no owner, and a step with no placement and no owner is the case the
/// role and individual audiences already route.
fn check_owner_is_a_standing_station(
    spec: &WorkflowSpec,
    stations: &[StationSpec],
    errs: &mut Vec<WorkflowLintError>,
) {
    if crate::station_tree::protocol_owner(spec).is_none() {
        return;
    }
    for why in crate::station_tree::validate_protocol_owners(std::slice::from_ref(spec), stations) {
        errs.push(err(spec, "", why));
    }
}

/// Phase 7, where a step stands: its `at` is an active station inside
/// the subtree of the row's owner (docs/design/station-tree.md §8 rule 3:
/// moving a protocol re-validates its steps against the new subtree). The
/// judgement is [`crate::station_tree::placement_failures`]', which until
/// backlog baac0b65 only a test over the platform bundle asked, so a row
/// edited and published live could place a step where the claim door
/// resolves no station.
fn check_steps_stand_in_the_owners_subtree(
    spec: &WorkflowSpec,
    stations: &[StationSpec],
    errs: &mut Vec<WorkflowLintError>,
) {
    for (step, why) in crate::station_tree::placement_failures(spec, stations, None) {
        errs.push(err(spec, &step, why));
    }
}

/// Whether `spec` names a station anywhere this lint judges — a
/// `station` audience on a step, the `at` one stands at, or an `owner`.
/// A door with no station roster refuses exactly these (no evidence is
/// not a pass) and judges every other spec as it always has: one that
/// names no station makes no claim a roster could refute.
pub fn names_a_station(spec: &WorkflowSpec) -> bool {
    crate::station_tree::protocol_owner(spec).is_some()
        || crate::station_tree::places_a_step(spec)
        || spec
            .steps
            .iter()
            .any(|s| matches!(s.audience, Some(crate::audience::Audience::Station(_))))
}

/// Phase 5: a decision must leave a record.
///
/// Phase 4 guarantees a human decision point ARRIVES with context;
/// this guarantees it LEAVES with one. They bind different moments:
/// context is a readiness concern and lives on a predecessor, but
/// required metadata is validated at COMPLETION — so the record
/// constraint belongs on the step itself (or its kind's bundle), and
/// a predecessor requirement satisfies Phase 4 while recording
/// nothing of the judgement.
///
/// WHY THIS IS A HARD ERROR. David, 2026-08-29: "Let's try to make
/// sure we can't lose my decisions again in the future. Data loss is
/// a real concern." Measured that day (cdfe2e1a): 62 of 100 completed
/// sign-off steps across every active workflow carried NOTHING — no
/// authored metadata, no notes. Not rare; the majority case, and
/// silent for nine days at a stretch. The remedy was settled by
/// experiment rather than escalation: among keys completers actually
/// write, `decision` (already the sign-off bundle's enum) dominates.
///
/// THE ORDER WAS FIX, THEN GATE. The fifteen affected workflows were
/// moved to require `decision` first (new versions, 2026-08-29/30,
/// registry writes), the seed bundles in the same change as this
/// rule — because a lint the seed corpus fails breaks startup rather
/// than preventing a defect.
///
/// UNSCOPED to category, unlike Phase 4, deliberately: Phase 4's
/// remedy (authoring real context) needs domain knowledge and so
/// left tenant workflows to someone who has it, but this phase's
/// remedy is one field the bundle already declares. The live corpus
/// carries it in every category and the seed bundles were brought
/// along in the same change.
fn check_decisions_leave_a_record(
    spec: &WorkflowSpec,
    registry: &StepRegistry,
    errs: &mut Vec<WorkflowLintError>,
) {
    // The same property Phase 4 keys on, for the same reason: ask the
    // registry, never compare a kind name (CLAUDE.md §9,
    // infra/lint/no-step-kind-match.sh).
    let is_approval = |step: &StepSpec| {
        registry
            .get(&step.kind)
            .is_some_and(|t| t.surface == "approval")
    };
    for step in spec.steps.iter().filter(|s| is_approval(s)) {
        let own_required = step.fields.iter().any(|f| f.required);
        let bundle_required = registry
            .get(&step.kind)
            .is_some_and(|t| t.fields.iter().any(|f| f.required));
        if own_required || bundle_required {
            continue;
        }
        errs.push(WorkflowLintError {
            workflow: spec.kind.clone(),
            step: step.title.clone(),
            reason: "is a decision point that can complete EMPTY: neither the step nor its \
                     kind's bundle requires any field, so what was decided is recorded only \
                     if the approver volunteers it — measured at 62 of 100 completed \
                     sign-offs carrying nothing (cdfe2e1a). Require `decision` on the step \
                     (the corpus' own shape, a new workflow version) so completion cannot \
                     lose the judgement. Context arriving is Phase 4's concern; the record \
                     leaving is this one's."
                .into(),
        });
    }
}

/// Phase 4: every `sign-off` step must be guaranteed some context.
///
/// WHY THIS IS A HARD ERROR AND NOT ADVICE. On 2026-08-28 the same
/// protocol-retro packet reached David EMPTY three times running: its
/// work steps carried 6,654 characters and the `review` sign-off
/// carried 14 — just `authority_role`. Each time it was hand-patched
/// and nothing structural changed, which is precisely why it recurred.
/// An audit that day found the shape everywhere: of 16 active
/// workflows with a sign-off, 12 had one that could be reached with
/// nothing on it, including every human decision point in the brewery
/// tenant — a CFO approving a tax filing, an owner approving a tap
/// launch.
///
/// David, 2026-08-28: *"All the expected info is a constraint on it
/// reaching that point in the protocol."*
///
/// THE CONSTRAINT IS SATISFIED BY THE PREDECESSOR, and that is the
/// load-bearing part. Required metadata is validated AT COMPLETION, so
/// a required field on the sign-off itself would refuse only after the
/// approver had already been shown an empty screen. A required field
/// on a step the sign-off DEPENDS ON means the packet cannot reach the
/// human until the context exists.
///
/// Deliberately narrow, in two directions.
///
/// SCOPED TO `sign-off` STEPS, because those are the ones a person is
/// blocked on. 69 agent-facing steps were still arriving blind when
/// this shipped (filed 1671bece), and failing those here would
/// quarantine most of the system at boot.
///
/// SCOPED TO `category = "platform"` WORKFLOWS — the ones this
/// deployment actually operates. The two worked-example tenants carry
/// 33 more blind sign-offs between them (brewery 11, used-device-shop
/// 22), and they are a real gap in the product story rather than an
/// internal one: `refurb-used/qa-certification` and
/// `support-rma/approve-rma` ask a person to approve with nothing on
/// the screen, exactly as `protocol-retro/review` did.
///
/// They are excluded on purpose rather than overlooked. Fixing them
/// means authoring what a QA certifier or an RMA approver needs to see,
/// which is domain knowledge; a generic placeholder field would satisfy
/// this lint while teaching a reader nothing, and a lint that can be
/// satisfied without solving the problem is worse than no lint. David,
/// 2026-08-28, chose this scope deliberately. Widening it is the right
/// move once someone who knows those domains fills them in.
fn check_sign_offs_are_not_blind(
    spec: &WorkflowSpec,
    registry: &StepRegistry,
    errs: &mut Vec<WorkflowLintError>,
) {
    let by_title: HashMap<&str, &StepSpec> =
        spec.steps.iter().map(|s| (s.title.as_str(), s)).collect();
    // ASK THE REGISTRY FOR THE PROPERTY, never compare a kind name.
    // `surface = "approval"` is what makes a step a human decision
    // point, and it is declared in step_types.toml — so a new kind that
    // renders an approval surface is covered the day it is added, with
    // no edit here. Comparing the step's kind against a literal kind
    // name would be exactly what `infra/lint/no-step-kind-match.sh`
    // refuses and CLAUDE.md §9 explains: step-kind names are data, and
    // core code dispatches on properties. (That lint greps text, so it
    // flags the offending shape even inside a comment — which is how
    // this note came to be phrased the long way round.)
    //
    // The obvious alternative — a non-empty `sign_offs_required` — was
    // measured and REJECTED: 5 of 16 sign-off steps declare none,
    // including `protocol-retro/review`, the exact packet that reached
    // David empty three times. A discriminator that misses the
    // motivating case is the wrong discriminator.
    let is_approval = |step: &StepSpec| {
        registry
            .get(&step.kind)
            .is_some_and(|t| t.surface == "approval")
    };
    for step in spec.steps.iter().filter(|s| is_approval(s)) {
        let own_required = step.fields.iter().any(|f| f.required);
        let own_procedure = step
            .metadata_defaults
            .get("procedure")
            .is_some_and(|v| !v.is_null());
        // A dependency that REQUIRES something cannot complete without
        // it, and this step cannot become ready until it completes.
        let dep_required = predicate_step_refs(&step.ready_when)
            .iter()
            .filter_map(|slug| by_title.get(slug.as_str()))
            .any(|dep| dep.fields.iter().any(|f| f.required));
        if own_required || own_procedure || dep_required {
            continue;
        }
        errs.push(WorkflowLintError {
            workflow: spec.kind.clone(),
            step: step.title.clone(),
            reason: format!(
                "is a sign-off that can be reached with no context: it declares no required \
                 fields and no `procedure`, and no step it depends on ({}) requires a field. \
                 A person opening this sees an empty screen with an Approve button. Add a \
                 required field to the step it depends on — required metadata is checked at \
                 COMPLETION, so putting it on the predecessor is what stops the packet \
                 reaching a human incomplete.",
                if predicate_step_refs(&step.ready_when).is_empty() {
                    "none".to_string()
                } else {
                    predicate_step_refs(&step.ready_when).join(", ")
                }
            ),
        });
    }
}

/// Validate every WorkflowSpec in a list. One call, every error
/// reported — used by the tenant seed bundles (`load_workflows_*`
/// returns a Vec).
pub fn validate_all(specs: &[WorkflowSpec], registry: &StepRegistry) -> Vec<WorkflowLintError> {
    let mut errs = Vec::new();
    for spec in specs {
        errs.extend(validate_workflow(spec, registry));
    }
    errs
}

/// **The publish gate.** A spec may occupy the ACTIVE slot only if
/// it is viable; `Err` carries every problem, in the order the lint
/// found them.
///
/// Runs against the process-resident StepType registry — the same
/// one `POST /api/workflows/_validate` uses — so an editor showing
/// "no problems" publishes cleanly, and a spec that publishes
/// cleanly boots cleanly.
///
/// Called by every registry write that can set `status = active`
/// (`publish`, `publish_authored`, `bootstrap_reconcile`) in BOTH
/// adapters. Draft writes deliberately do NOT call it: a draft is
/// work in progress and may be saved in any state.
pub fn gate_active(spec: &WorkflowSpec) -> Result<(), Vec<WorkflowLintError>> {
    gate_active_with(spec, &StepRegistry::v1())
}

/// [`gate_active`] judged against the ACTIVE station rows as well: a
/// `station` audience must name one, an `owner` must be an active
/// standing one (backlog e9bb77b3), and a step's `at` must stand in that
/// owner's subtree (backlog baac0b65). What every publish door and the
/// editor's dry run call when they hold the station registry, and what
/// `boss tenant check` calls over the platform station bundle. `stations`
/// may carry retired rows; only active ones answer.
pub fn gate_active_at(
    spec: &WorkflowSpec,
    stations: &[StationSpec],
) -> Result<(), Vec<WorkflowLintError>> {
    gate_active_against(spec, &StepRegistry::v1(), Some(stations))
}

/// [`gate_active`] against a caller-supplied registry — for the
/// batch paths that would otherwise rebuild the StepType registry
/// once per spec.
pub fn gate_active_with(
    spec: &WorkflowSpec,
    registry: &StepRegistry,
) -> Result<(), Vec<WorkflowLintError>> {
    gate_active_against(spec, registry, None)
}

fn gate_active_against(
    spec: &WorkflowSpec,
    registry: &StepRegistry,
    stations: Option<&[StationSpec]>,
) -> Result<(), Vec<WorkflowLintError>> {
    let mut errs =
        validate_workflow_against(spec, registry, stations, DeclarationCheck::Prospective);
    errs.extend(scratch_binding_problems(spec));
    if errs.is_empty() { Ok(()) } else { Err(errs) }
}

/// Viability for an idempotent publication replay of an existing row.
pub(crate) fn gate_viability_at(
    spec: &WorkflowSpec,
    stations: Option<&[StationSpec]>,
) -> Result<(), Vec<WorkflowLintError>> {
    let errs = validate_workflow_against(
        spec,
        &StepRegistry::v1(),
        stations,
        DeclarationCheck::Historical,
    );
    if errs.is_empty() { Ok(()) } else { Err(errs) }
}

/// Apply only to prospective publication. Historically pinned specs
/// and exact replays keep the declaration recorded with their version.
pub(crate) fn new_durable_declaration_problems(spec: &WorkflowSpec) -> Vec<WorkflowLintError> {
    let mut problems = scratch_binding_problems(spec);
    check_station_return_contract(spec, DeclarationCheck::Prospective, &mut problems);
    check_admission_tag_requirements(spec, &mut problems);
    check_duplicate_fold(spec, &mut problems);
    problems
}

/// An invalid required set would refuse every arrival at a station
/// using the workflow. Catch it before a new version goes active
/// (review b8d87d1b of 1742886c).
fn check_admission_tag_requirements(spec: &WorkflowSpec, errs: &mut Vec<WorkflowLintError>) {
    if let Some(required) = spec
        .metadata
        .get(crate::tag_kinds::REQUIRED_ADMISSION_TAG_KINDS)
        && let Err(why) = crate::tag_kinds::validate_requirements(required)
    {
        errs.push(err(spec, "", why));
    }
}

/// A fold declaration the frame's return could not read would hold every
/// packet a station admits on it (631e65d8).
fn check_duplicate_fold(spec: &WorkflowSpec, errs: &mut Vec<WorkflowLintError>) {
    if let Err(why) = crate::duplicate_fold::declared(spec) {
        errs.push(err(spec, "", why));
    }
}

fn scratch_binding_problems(spec: &WorkflowSpec) -> Vec<WorkflowLintError> {
    let mut problems = Vec::new();
    for declaration in ["immutable_fields", "guarded_fields"] {
        let Some(fields) = spec.metadata_schema[declaration].as_array() else {
            continue;
        };
        for key in fields.iter().filter_map(Value::as_str) {
            if crate::scratch::is_scratch(key) {
                problems.push(err(
                    spec,
                    "",
                    format!(
                        "metadata_schema.{declaration} declares `{key}`, but scratch.* is purged at close"
                    ),
                ));
            }
        }
    }
    problems
}

/// The wire shape for a list of lint problems: `[{step, reason,
/// message}]`. One definition so the author-time dry run
/// (`_validate`, 200 + `ok:false`) and the publish refusal (422)
/// hand the editor the same JSON to render.
pub fn problems_json(errs: &[WorkflowLintError]) -> Vec<Value> {
    errs.iter()
        .map(|e| {
            serde_json::json!({
                "step": e.step,
                "reason": e.reason,
                "message": e.to_string(),
            })
        })
        .collect()
}

fn err(spec: &WorkflowSpec, step: &str, reason: impl Into<String>) -> WorkflowLintError {
    WorkflowLintError {
        workflow: spec.kind.clone(),
        step: step.to_string(),
        reason: reason.into(),
    }
}

fn check_station_return_contract(
    spec: &WorkflowSpec,
    declaration_check: DeclarationCheck,
    errs: &mut Vec<WorkflowLintError>,
) {
    use crate::station_frames::{AT_STATION, hand_off_guarantees_return_field};

    let contract = match crate::station_returns::ReturnContract::read(spec) {
        Ok(Some(contract)) => contract,
        Ok(None) => return,
        Err(why) => {
            errs.push(err(spec, "", why));
            return;
        }
    };
    // The writer honours only what this reads; a declaration it would
    // refuse is refused here, and credits nothing.
    let outputs = match crate::station_returns::packet_outputs(spec, &contract) {
        Ok(outputs) => outputs.unwrap_or_default(),
        Err(why) => {
            errs.push(err(spec, "", why));
            Vec::new()
        }
    };
    for step in &spec.steps {
        let Some(terminal) = &step.terminal else {
            continue;
        };
        let Some(outcome) = contract
            .outcomes
            .iter()
            .find(|outcome| outcome.outcome == terminal.outcome)
        else {
            errs.push(err(
                spec,
                &step.title,
                format!(
                    "metadata.returns does not declare terminal outcome `{}`",
                    terminal.outcome
                ),
            ));
            continue;
        };
        // A required field on a completed step belongs to that step, not
        // to the packet: it reaches the packet only through a declared
        // packet output, which the frame's pop writes from its producer.
        // That is a guarantee only when this terminal cannot be reached
        // without the producer COMPLETING (dbcc0fed, D9(b)) and that
        // completion supplies the field at its declared type.
        let completed = completed_before(spec, step);
        for field in &outcome.required_fields {
            let guaranteed = outputs.iter().any(|output| {
                &output.packet_field == field
                    && completed.contains(output.producer.title.as_str())
                    && (declaration_check == DeclarationCheck::Historical
                        || output.producer.kind != AT_STATION
                        || hand_off_guarantees_return_field(output.field))
            });
            if !guaranteed {
                errs.push(err(
                    spec,
                    &step.title,
                    format!(
                        "metadata.returns requires packet field `{field}` without a guaranteed \
                         packet output: no metadata.packet_outputs entry copies it from a required \
                         field a step must supply before this terminal completes; at-station \
                         completion supplies only compatible returned, frame_id and returned_at fields"
                    ),
                ));
            }
        }
    }
}

/// `step` and every step that must have COMPLETED before it can be
/// ready: the `steps.<slug>.done` conjuncts of its `ready_when` (`done`
/// reads completed, never skipped), closed over those steps' own.
/// Deliberately syntactic and conservative: a disjunction, a negation,
/// or any other test guarantees nothing, so a shape this cannot prove
/// leaves the field named rather than credited.
fn completed_before<'a>(spec: &'a WorkflowSpec, step: &'a StepSpec) -> HashSet<&'a str> {
    fn required_done(expr: &boss_expr::Expr, out: &mut Vec<String>) {
        match expr {
            boss_expr::Expr::BinaryOp(boss_expr::BinaryOp::And, left, right) => {
                required_done(left, out);
                required_done(right, out);
            }
            boss_expr::Expr::Identifier(path)
                if path.len() == 3 && path[0] == "steps" && path[2] == "done" =>
            {
                out.push(path[1].clone());
            }
            _ => {}
        }
    }
    let by_title: HashMap<&str, &StepSpec> =
        spec.steps.iter().map(|s| (s.title.as_str(), s)).collect();
    let mut seen = HashSet::new();
    let mut stack = vec![step];
    while let Some(current) = stack.pop() {
        if !seen.insert(current.title.as_str()) {
            continue;
        }
        let mut slugs = Vec::new();
        if let Ok(expr) = boss_expr::parse(&current.ready_when) {
            required_done(&expr, &mut slugs);
        }
        stack.extend(slugs.iter().filter_map(|slug| by_title.get(slug.as_str())));
    }
    seen
}

// ---------------------------------------------------------------------------
// Phases 1–3 — viability
// ---------------------------------------------------------------------------

fn check_viability(
    spec: &WorkflowSpec,
    registry: &StepRegistry,
    errs: &mut Vec<WorkflowLintError>,
) {
    let slugs: HashSet<&str> = spec.steps.iter().map(|s| s.title.as_str()).collect();

    // Duplicate slugs make every `steps.<slug>` reference ambiguous.
    let mut seen = HashSet::new();
    for s in &spec.steps {
        if !seen.insert(s.title.as_str()) {
            errs.push(err(
                spec,
                &s.title,
                "duplicate step title (slugs must be unique)",
            ));
        }
    }

    // ----- Phase 1: structural invariants -----
    let triggers: Vec<&StepSpec> = spec
        .steps
        .iter()
        .filter(|s| s.ready_when.trim() == "true")
        .collect();
    if triggers.is_empty() {
        errs.push(err(
            spec,
            "",
            "no trigger step (none with ready_when = \"true\")",
        ));
    }
    let terminals: Vec<&StepSpec> = spec.steps.iter().filter(|s| s.terminal.is_some()).collect();
    if terminals.is_empty() {
        errs.push(err(spec, "", "no terminal step (none carries an outcome)"));
    }

    // Predicate refs must resolve, and must parse.
    for s in &spec.steps {
        if s.ready_when.trim().is_empty() {
            errs.push(err(spec, &s.title, "empty ready_when predicate"));
            continue;
        }
        if boss_expr::parse(&s.ready_when).is_err() {
            errs.push(err(
                spec,
                &s.title,
                format!("ready_when does not parse: `{}`", s.ready_when),
            ));
            continue;
        }
        for r in predicate_step_refs(&s.ready_when) {
            if !slugs.contains(r.as_str()) {
                errs.push(err(
                    spec,
                    &s.title,
                    format!("ready_when references unknown step `{r}`"),
                ));
            }
        }
    }

    // Dependency edges: A → B iff B.ready_when references A.
    let deps: HashMap<String, Vec<String>> = spec
        .steps
        .iter()
        .map(|s| (s.title.clone(), predicate_step_refs(&s.ready_when)))
        .collect();

    if let Some(cycle) = find_cycle(&spec.steps, &deps) {
        errs.push(err(
            spec,
            "",
            format!("ready_when predicates form a cycle: {}", cycle.join(" → ")),
        ));
        return; // reachability + fork coverage assume acyclic.
    }

    // Every leaf (referenced by no successor) must be a declared
    // terminal — otherwise it dead-ends the Job.
    let referenced: HashSet<&str> = deps.values().flatten().map(|s| s.as_str()).collect();
    for s in &spec.steps {
        let is_leaf = !referenced.contains(s.title.as_str());
        if is_leaf && s.terminal.is_none() {
            errs.push(err(
                spec,
                &s.title,
                "leaf step is not a terminal (nothing depends on it and it carries no outcome)",
            ));
        }
    }

    // ----- Phase 2: reachability -----
    let forward = reachable_forward(&spec.steps, &deps, &triggers);
    let backward = reachable_backward(&spec.steps, &deps, &terminals);
    for s in &spec.steps {
        if !forward.contains(s.title.as_str()) {
            errs.push(err(spec, &s.title, "unreachable from any trigger"));
        } else if !backward.contains(s.title.as_str()) {
            errs.push(err(spec, &s.title, "cannot reach any terminal"));
        }
    }

    // ----- Phase 3: fork coverage -----
    check_fork_coverage(spec, registry, &deps, errs);
}

/// DFS cycle detection over the predicate dependency graph. Returns
/// the offending chain (slugs) if a cycle exists.
fn find_cycle(steps: &[StepSpec], deps: &HashMap<String, Vec<String>>) -> Option<Vec<String>> {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        Visiting,
        Done,
    }
    fn dfs(
        node: &str,
        deps: &HashMap<String, Vec<String>>,
        state: &mut HashMap<String, Mark>,
        stack: &mut Vec<String>,
    ) -> Option<Vec<String>> {
        state.insert(node.to_string(), Mark::Visiting);
        stack.push(node.to_string());
        for dep in deps.get(node).into_iter().flatten() {
            // Edge node depends-on dep; walk toward predecessors to
            // surface a readable cycle chain.
            match state.get(dep.as_str()).copied() {
                Some(Mark::Visiting) => {
                    let mut chain = stack.clone();
                    chain.push(dep.clone());
                    return Some(chain);
                }
                Some(Mark::Done) => {}
                None => {
                    if let Some(c) = dfs(dep, deps, state, stack) {
                        return Some(c);
                    }
                }
            }
        }
        stack.pop();
        state.insert(node.to_string(), Mark::Done);
        None
    }

    let mut state: HashMap<String, Mark> = HashMap::new();
    let mut stack: Vec<String> = Vec::new();
    for s in steps {
        if !state.contains_key(s.title.as_str()) {
            if let Some(c) = dfs(&s.title, deps, &mut state, &mut stack) {
                return Some(c);
            }
            stack.clear();
        }
    }
    None
}

/// BFS forward from the triggers: a step B is reachable once any step
/// it depends on is reachable (or it is itself a trigger).
fn reachable_forward(
    steps: &[StepSpec],
    deps: &HashMap<String, Vec<String>>,
    triggers: &[&StepSpec],
) -> HashSet<String> {
    let mut reached: HashSet<String> = triggers.iter().map(|t| t.title.clone()).collect();
    let mut changed = true;
    while changed {
        changed = false;
        for s in steps {
            if reached.contains(s.title.as_str()) {
                continue;
            }
            let any_dep_reached = deps
                .get(s.title.as_str())
                .into_iter()
                .flatten()
                .any(|d| reached.contains(d.as_str()));
            if any_dep_reached {
                reached.insert(s.title.clone());
                changed = true;
            }
        }
    }
    reached
}

/// BFS backward from the terminals: a step A can reach a terminal if
/// it is one, or if some step that depends on A can.
fn reachable_backward(
    steps: &[StepSpec],
    deps: &HashMap<String, Vec<String>>,
    terminals: &[&StepSpec],
) -> HashSet<String> {
    let mut reached: HashSet<String> = terminals.iter().map(|t| t.title.clone()).collect();
    let mut changed = true;
    while changed {
        changed = false;
        for s in steps {
            for dep in deps.get(s.title.as_str()).into_iter().flatten() {
                // s depends on dep, so dep can reach whatever s can.
                if reached.contains(s.title.as_str()) && !reached.contains(dep.as_str()) {
                    reached.insert(dep.clone());
                    changed = true;
                }
            }
        }
    }
    reached
}

/// Phase 3: for every fork point (a step whose outcome ≥2 successors
/// discriminate on), prove the successors cover every value the
/// discriminating enum can take, or that a wildcard fallback handles
/// the open-ended case.
fn check_fork_coverage(
    spec: &WorkflowSpec,
    registry: &StepRegistry,
    deps: &HashMap<String, Vec<String>>,
    errs: &mut Vec<WorkflowLintError>,
) {
    for fork in &spec.steps {
        let successors: Vec<&StepSpec> = spec
            .steps
            .iter()
            .filter(|s| {
                deps.get(s.title.as_str())
                    .is_some_and(|d| d.contains(&fork.title))
            })
            .collect();
        if successors.len() < 2 {
            continue; // not a fork.
        }
        // Which of fork's metadata fields do successors branch on?
        let fields = discriminator_fields(&fork.title, &successors);
        // A fallback successor is one satisfied by `fork` completing
        // with NO particular metadata (references fork.done only).
        let has_fallback = successors.iter().any(|s| {
            eval_pred(
                &s.ready_when,
                &synth_fork_payload(spec, registry, deps, &fork.title, None),
            ) == Some(true)
        });

        for field in &fields {
            match enum_domain(registry, fork, field) {
                Some(values) => {
                    for v in &values {
                        let payload = synth_fork_payload(
                            spec,
                            registry,
                            deps,
                            &fork.title,
                            Some((field, Value::String(v.clone()))),
                        );
                        let covered = successors.iter().any(|s| {
                            eval_pred(&s.ready_when, &payload) == Some(true)
                                || (s.terminal.is_some()
                                    && eval_pred(&s.ready_when, &marked(&s.ready_when, &payload))
                                        == Some(true))
                        });
                        if !covered {
                            errs.push(err(
                                spec,
                                &fork.title,
                                format!(
                                    "fork outcome {field} = \"{v}\" is handled by no successor (orphan outcome)"
                                ),
                            ));
                        }
                    }
                }
                None => {
                    // Free-text / open-ended discriminator: D9 requires
                    // an explicit wildcard fallback.
                    if !has_fallback {
                        errs.push(err(
                            spec,
                            &fork.title,
                            format!(
                                "fork over free-text `{field}` needs a fallback successor (ready_when = \"steps.{}.done\")",
                                fork.title
                            ),
                        ));
                    }
                }
            }
        }
    }
}

/// The metadata fields of `fork` that the successors' predicates read
/// (`steps.<fork>.metadata.<field>`).
fn discriminator_fields(fork: &str, successors: &[&StepSpec]) -> Vec<String> {
    let mut fields = Vec::new();
    for s in successors {
        let Ok(expr) = boss_expr::parse(&s.ready_when) else {
            continue;
        };
        for path in boss_expr::references(&expr) {
            if path.len() == 4 && path[0] == "steps" && path[1] == fork && path[2] == "metadata" {
                let f = path[3].clone();
                if !fields.contains(&f) {
                    fields.push(f);
                }
            }
        }
    }
    fields
}

/// The declared enum values of `field` on the fork step, if the
/// field_type is pipe-shaped (`a|b|c`). `None` for free-text fields.
///
/// An **inline** field authored on the step itself wins over the
/// StepType's field of the same name — so a tenant seed can declare a
/// fork's outcome vocabulary as data (keeping the core StepType generic)
/// and still get exhaustive fork-coverage checking, exactly as Phase-0
/// already type-checks inline `metadata_defaults`.
fn enum_domain(registry: &StepRegistry, fork: &StepSpec, field: &str) -> Option<Vec<String>> {
    let field_type = fork
        .fields
        .iter()
        .find(|f| f.name == field)
        .map(|f| f.field_type.to_string())
        .or_else(|| {
            let st = registry.get(&fork.kind)?;
            st.fields
                .iter()
                .find(|f| f.name == field)
                .map(|f| f.field_type.to_string())
        })?;
    if field_type.contains('|') {
        Some(field_type.split('|').map(|s| s.to_string()).collect())
    } else {
        None
    }
}

/// Build a synthetic predicate payload where `fork` has completed
/// (optionally with one metadata field set), every other step is
/// not-done. Used to probe successor coverage at lint time.
/// `fork` plus every step it transitively depends on — the set that
/// must have completed for the fork to have completed.
///
/// `deps[x]` is what x depends on, so this walks upstream. The
/// `seen` guard also terminates on a malformed cyclic edge set; the
/// lint reports the cycle separately and must not hang first.
fn ancestors_inclusive<'a>(
    deps: &'a HashMap<String, Vec<String>>,
    fork: &'a str,
) -> HashSet<&'a str> {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut stack = vec![fork];
    while let Some(cur) = stack.pop() {
        if !seen.insert(cur) {
            continue;
        }
        for parent in deps.get(cur).into_iter().flatten() {
            stack.push(parent.as_str());
        }
    }
    seen
}

fn synth_fork_payload(
    spec: &WorkflowSpec,
    registry: &StepRegistry,
    deps: &HashMap<String, Vec<String>>,
    fork: &str,
    field: Option<(&str, Value)>,
) -> Value {
    // A fork cannot complete before the steps it depends on have, so a
    // payload where the fork is the ONLY done step describes a state
    // the engine can never reach. It matters because an ancestor's
    // required fields are set BY its completion: marking only the fork
    // done leaves an ancestor's key absent, and a successor reading it
    // then looks uncoverable (or, worse, coverable for the wrong
    // reason) on a graph that behaves correctly at run time.
    let done_set = ancestors_inclusive(deps, fork);
    let mut steps = serde_json::Map::new();
    for s in &spec.steps {
        let done = done_set.contains(s.title.as_str());
        // Model what a materialized step ACTUALLY looks like, because
        // `boss-expr` errors on a missing identifier rather than reading
        // it as null — and an erroring predicate is indistinguishable
        // here from a false one.
        //
        // A payload that named only the fork's own field reported every
        // fork outcome as an orphan for any successor whose predicate
        // ALSO read a second step's metadata. That is the shape of every
        // RE-ROUTING protocol ("this branch is reachable from triage, or
        // from the investigation that reached the same conclusion later")
        // — the lint refused to let anyone publish one.
        //
        // Two layers, and which apply depends on whether the step has
        // run — because that is what decides whether a key is there:
        //   1. `metadata_defaults`, on EVERY step. Stamped at
        //      materialization, so a pending step already carries them
        //      (verified live: an open packet's `closed` step holds its
        //      `outcome_kind` default while still pending).
        //   2. declared fields as null, on DONE steps only. Completion
        //      is what sets them, and a required field is validated at
        //      done — so a step that has run has its keys, and one that
        //      has not does not. Seeding them on a pending step would
        //      make the lint MORE permissive than the engine: the clause
        //      would read false here and error there, and an orphan
        //      covered only by that clause would pass the gate and then
        //      never become ready.
        let mut metadata = serde_json::Map::new();
        if let Value::Object(defaults) = &s.metadata_defaults {
            for (k, v) in defaults {
                metadata.insert(k.clone(), v.clone());
            }
        }
        if done {
            for f in s.fields.iter().map(|f| f.name.to_string()).chain(
                registry
                    .get(&s.kind)
                    .into_iter()
                    .flat_map(|st| st.fields.iter().map(|f| f.name.to_string())),
            ) {
                metadata.entry(f).or_insert(Value::Null);
            }
        }
        if let (true, Some((f, v))) = (s.title == fork, &field) {
            // The discriminator under test wins over any default: this
            // payload exists to ask "what happens when the fork completes
            // with THIS value".
            metadata.insert((*f).to_string(), v.clone());
        }
        let metadata = Value::Object(metadata);
        steps.insert(
            s.title.clone(),
            serde_json::json!({ "done": done, "metadata": metadata }),
        );
    }
    serde_json::json!({
        "subject": {},
        "job": { "metadata": {} },
        "steps": Value::Object(steps),
    })
}

/// `payload` with the marks `src` waits for set: each
/// `job.metadata.<key> = "<value>"` it states.
///
/// A TERMINAL MAY WAIT FOR A MARK (see `check_terminals_hold_on_create`),
/// so an outcome that leads to one is handled: `admit` at the loading dock
/// leads to `boarded` once the packet is marked `merged` (4d416279). A mark
/// only. `job.returned`, `job.unheld` and the rest are not things a packet
/// is marked with, so a fork whose successors read those still has to say
/// where it goes when none of them is as hoped.
fn marked(src: &str, payload: &Value) -> Value {
    fn marks(expr: &boss_expr::Expr, found: &mut serde_json::Map<String, Value>) {
        use boss_expr::{BinaryOp, Expr};
        match expr {
            Expr::BinaryOp(BinaryOp::Eq, path, value) => {
                if let (Expr::Identifier(path), Expr::Literal(boss_expr::Value::String(value))) =
                    (path.as_ref(), value.as_ref())
                    && let [job, metadata, key] = path.as_slice()
                    && job == "job"
                    && metadata == "metadata"
                {
                    found.insert(key.clone(), Value::String(value.clone()));
                }
            }
            Expr::BinaryOp(BinaryOp::And | BinaryOp::Or, left, right) => {
                marks(left, found);
                marks(right, found);
            }
            _ => {}
        }
    }
    let mut found = serde_json::Map::new();
    if let Ok(expr) = boss_expr::parse(src) {
        marks(&expr, &mut found);
    }
    let mut payload = payload.clone();
    payload["job"]["metadata"] = Value::Object(found);
    payload
}

fn eval_pred(src: &str, payload: &Value) -> Option<bool> {
    let expr = boss_expr::parse(src).ok()?;
    let ctx = boss_expr::Context {
        payload,
        helpers: &boss_expr::NoHelpers,
    };
    boss_expr::eval(&expr, &ctx).ok()?.as_bool()
}

// ---------------------------------------------------------------------------
// Phase 6 — a job-metadata-gated terminal must hold on create
// ---------------------------------------------------------------------------

/// A terminal that is READY the instant the Job opens is completed by
/// the dispatcher's complete-on-ready rule before any step can be
/// filled — the Job closes at that outcome on create. That is fine for
/// a terminal gated on real work (its step dependencies are not done
/// yet), but a terminal gated on a JOB-METADATA MARKER exists precisely
/// to WAIT until a person or agent sets the marker; if it is ready while
/// the marker is absent, the gate is a no-op.
///
/// The footgun is `job.metadata.x != ""` / `!= "y"` / `NOT
/// job.metadata.x`. A missing path resolves to `Absent`, which is
/// UNEQUAL to every literal and FALSE in boolean position (boss-expr,
/// design 7b756357) — so each of those reads TRUE over an absent
/// marker. `incident-post-mortem` v1 shipped `superseded_by != ""` on
/// its `superseded` terminal and auto-superseded every packet the
/// instant it opened, before any step could be filled (cb9661fe,
/// reproduced live 2026-09-07). It is the same shape the `abandoned`,
/// `cancelled` and `proven` terminals were each hand-fixed against
/// (registry.rs) — now caught for every workflow, at the author-time
/// dry run and the publish gate, so no new version can ship it.
///
/// Scoped to terminals that reference `job.metadata`: one gated purely
/// on step completions holds on its own here (its steps are not done at
/// create), and a `result != "ok"` failure branch reads a step's OWN
/// required-at-done metadata, not the Job's — neither is a broken
/// marker gate.
fn check_terminals_hold_on_create(spec: &WorkflowSpec, errs: &mut Vec<WorkflowLintError>) {
    let payload = synth_fresh_job_payload(spec);
    for step in spec.steps.iter().filter(|s| s.terminal.is_some()) {
        if !predicate_refs_job_metadata(&step.ready_when) {
            continue;
        }
        if eval_pred(&step.ready_when, &payload) == Some(true) {
            errs.push(err(
                spec,
                &step.title,
                format!(
                    "is a terminal gated on a job-metadata marker that is READY on a \
                     freshly-created Job (ready_when = `{}`): the marker is absent at create, \
                     yet the predicate reads true, so the dispatcher's complete-on-ready rule \
                     closes the Job at this outcome before any step is filled. A missing \
                     metadata path is `Absent` — unequal to every literal and false in \
                     boolean position — so `!= \"\"`, `!= \"x\"` and `NOT job.metadata.x` all \
                     read true when the marker is unset. Test a present, non-empty marker \
                     with `job.metadata.<field> > \"\"`, or an exact value with `= \"<value>\"`; \
                     both read false when the marker is absent, so the terminal waits until it \
                     is set.",
                    step.ready_when
                ),
            ));
        }
    }
}

/// A freshly-created Job as the dispatcher first reconciles it: trigger
/// steps are `Completed` at materialization (they describe a
/// job-creation condition and have no work of their own), every other
/// step is still pending, and `job.metadata` is empty — a Job opened
/// with no metadata is the minimal case the gate must survive. Each
/// step's metadata carries its `metadata_defaults` (stamped at
/// materialization, present even while pending) plus, on the done
/// triggers, its declared fields as null, mirroring what a materialized
/// step actually looks like so a predicate evaluates here as it does at
/// run time.
fn synth_fresh_job_payload(spec: &WorkflowSpec) -> Value {
    let mut steps = serde_json::Map::new();
    for s in &spec.steps {
        let done = s.ready_when.trim() == "true";
        let mut metadata = serde_json::Map::new();
        if let Value::Object(defaults) = &s.metadata_defaults {
            for (k, v) in defaults {
                metadata.insert(k.clone(), v.clone());
            }
        }
        if done {
            for f in s.fields.iter().map(|f| f.name.to_string()) {
                metadata.entry(f).or_insert(Value::Null);
            }
        }
        steps.insert(
            s.title.clone(),
            serde_json::json!({ "done": done, "metadata": Value::Object(metadata) }),
        );
    }
    serde_json::json!({
        "subject": {},
        "job": { "metadata": {} },
        "steps": Value::Object(steps),
    })
}

// ---------------------------------------------------------------------------
// Phase 0 — metadata default value shapes (carried over from v1)
// ---------------------------------------------------------------------------

/// Every value present in a step's `metadata_defaults` matches the
/// StepType field's declared `field_type`.
///
/// Catches a bad enum literal — e.g. `channel = "in-person"` when the
/// field's enum is `email|phone|meeting|demo|other` — at
/// Workflow-load time, so it fails fast instead of surfacing at
/// step-completion time mid-run.
///
/// Permissive about placeholders: empty strings on date / date-time /
/// uri fields are accepted (seeds leave these blank for
/// completion-time fill). Templated values like `"{subject.id}"` pass
/// through. Unknown field names are ignored. Skipped for unknown step
/// kinds (a separate error class).
fn check_metadata_defaults_values(
    spec: &WorkflowSpec,
    step: &StepSpec,
    registry: &StepRegistry,
    errs: &mut Vec<WorkflowLintError>,
) {
    let Some(step_type) = registry.get(&step.kind) else {
        return;
    };
    let Some(metadata) = step.metadata_defaults.as_object() else {
        return;
    };

    for field in &step_type.fields {
        let Some(value) = metadata.get(field.name) else {
            continue;
        };
        if is_placeholder_default(field.field_type, value) {
            continue;
        }
        if let Some(reason) = check_field_value(field.field_type, value, field.name) {
            errs.push(WorkflowLintError {
                workflow: spec.kind.clone(),
                step: step.title.clone(),
                reason,
            });
        }
    }

    // Inline authoring: step-authored fields get the same
    // defaults-shape check as the kind bundle's fields.
    for field in &step.fields {
        let Some(value) = metadata.get(&field.name) else {
            continue;
        };
        if is_placeholder_default(&field.field_type, value) {
            continue;
        }
        if let Some(reason) = check_field_value(&field.field_type, value, &field.name) {
            errs.push(WorkflowLintError {
                workflow: spec.kind.clone(),
                step: step.title.clone(),
                reason,
            });
        }
    }
}

/// The keys a signer writes with the signature itself — the decision,
/// its time and a comment. The sign-off surface holds the same list as
/// `TRIO` (infra/step-plugins/sign-off.js); the two are held equal by
/// tests/a_presence_step_declares_what_it_signs.rs (CLAUDE.md §9a).
pub const SIGNERS_OWN_KEYS: [&str; 3] = ["decision", "decided_at", "comment"];

/// Phase 10: a step that requires presence declares the fields it signs
/// (design 1ce67f7e, the rule David added on `completer`, 2026-10-07:
/// "anything an approval depends on must be rendered onto the step being
/// signed … and the workflow lint checks that a presence step declares
/// the fields it signs").
///
/// A presence stamp binds the STEP — `step_shape_hash(title, metadata)`
/// — not the job, and since that design the stamps alone carry the
/// step's completion, sent by any actor. So whatever the approval
/// depends on has to BE on the step: an ops-request renders its plan,
/// verb, host, args and the plan's hash onto `approve`; publish-to-github
/// copies the measured shas there. A presence step that declares no
/// field but the signer's own decision signs a title and a yes: what was
/// approved lives somewhere the signature does not cover, and can be
/// changed after it without voiding anything.
///
/// Judged on the declaration, which is what a lint can read: at least
/// one field outside [`SIGNERS_OWN_KEYS`]. It cannot prove the declared
/// fields are the RIGHT ones; it refuses the row that names none.
/// Measured when written: all eight presence steps of the platform
/// bundle, and the same eight active on the live registry, declare one.
fn check_presence_steps_declare_what_they_sign(
    spec: &WorkflowSpec,
    step: &StepSpec,
    registry: &StepRegistry,
    errs: &mut Vec<WorkflowLintError>,
) {
    let floor = registry
        .get(&step.kind)
        .map(|t| t.assurance_floor)
        .unwrap_or_default();
    let required = step.assurance_required.unwrap_or_default().max(floor);
    if required <= boss_core::job::Assurance::Session {
        return;
    }
    let signs = step
        .fields
        .iter()
        .any(|f| !SIGNERS_OWN_KEYS.contains(&f.name.as_str()));
    if signs {
        return;
    }
    errs.push(WorkflowLintError {
        workflow: spec.kind.clone(),
        step: step.title.clone(),
        reason: format!(
            "requires presence and declares no field it signs: a passkey stamp binds this \
             step's title and metadata and nothing else on the packet, so what the approval \
             depends on must be rendered onto the step and declared in its `fields` (as \
             ops-request's approve declares plan, verb, host, args and rendered_plan_sha256). \
             The signer's own keys ({}) do not count — they are the signature's answer, not \
             what it answers.",
            SIGNERS_OWN_KEYS.join(", ")
        ),
    });
}

/// True when the value is an obvious placeholder rather than a real
/// default (e.g. `""` for a date field a downstream step populates at
/// completion time).
/// Every step-authored field declares a type the completion validator
/// can run: a builtin or a `|` enum ([`field_type_problem`], the one
/// grammar). The validator refuses every value of an unknown type, so a
/// row that published one would describe a step no executor can
/// complete; refused here instead, naming the field (backlog fcae2bfa —
/// emergency-merge v1's `receipt_verdict = "green"`).
fn check_field_types_are_known(
    spec: &WorkflowSpec,
    step: &StepSpec,
    errs: &mut Vec<WorkflowLintError>,
) {
    for field in &step.fields {
        if let Some(why) = field_type_problem(&field.field_type) {
            errs.push(WorkflowLintError {
                workflow: spec.kind.clone(),
                step: step.title.clone(),
                reason: format!("field '{}': {why}", field.name),
            });
        }
    }
}

/// Phase 9: a field's declared `writer` is a principal some server-side
/// credential door resolves (backlog 6c9183de, review S4 of car
/// 1e603cfd, 2026-09-26). The step doors admit a declared writer ONLY
/// through a [`crate::field_writer::CredentialedCaller`] a door
/// inserted, never through the self-asserted id — so a writer no door
/// resolves is satisfied by no caller at all. A typo (`runner:osp`), an
/// empty string, or `runner:ops` declared before its door is mounted
/// would lock that key against every writer, and a required one would
/// wedge the step's completion with no way to fill it. Refused here,
/// naming the step, the field, the writer and the principals that are
/// resolvable, rather than discovered as a 409 on a live packet.
///
/// `resolvable` is [`crate::field_writer::RESOLVABLE_PRINCIPALS`] in
/// every call but the tests, which hand it a list to prove the rule
/// reads the list and not a spelling of its own.
fn check_writers_are_resolvable(
    spec: &WorkflowSpec,
    step: &StepSpec,
    resolvable: &[&str],
    errs: &mut Vec<WorkflowLintError>,
) {
    if let Err(reason) = crate::qualified_slice::validate_declaration(&step.metadata_defaults) {
        errs.push(WorkflowLintError {
            workflow: spec.kind.clone(),
            step: step.title.clone(),
            reason,
        });
    }
    if step
        .metadata_defaults
        .get(crate::credential_executor::KEY)
        .is_some()
    {
        errs.push(WorkflowLintError {
            workflow: spec.kind.clone(),
            step: step.title.clone(),
            reason: "credential executor is a step executor declaration, never a metadata default"
                .into(),
        });
    }
    // An executor KIND (factory taxonomy M3, item 0a78f8f8) is not a
    // principal: whether a registry declares it is the declaration lint's
    // (`pools::validate_step_declarations`), and only its SHAPE is judged
    // here, at every publish — a kind prefix naming nothing is refused.
    match step
        .executor
        .as_deref()
        .map(|e| (e, crate::step_executor::ExecutorDemand::parse(e)))
    {
        Some((_, Err(malformed))) => errs.push(WorkflowLintError {
            workflow: spec.kind.clone(),
            step: step.title.clone(),
            reason: malformed,
        }),
        Some((executor, Ok(None))) if !resolvable.contains(&executor) => {
            errs.push(WorkflowLintError {
                workflow: spec.kind.clone(), step: step.title.clone(),
                reason: format!("executor `{executor}` is not a principal a deployed credential door resolves; refusing a step no caller could execute"),
            });
        }
        _ => {}
    }
    for field in &step.fields {
        let Some(writer) = field.writer.as_deref() else {
            continue;
        };
        // THE PROTOCOL IS NOT THE DECLARED WRITER (backlog 6c9183de,
        // review S1): a default projects into the key at admission and
        // into a step a re-pin inserts, so the row itself would write a
        // key it reserves to someone else.
        if step.metadata_defaults.get(&field.name).is_some() {
            errs.push(WorkflowLintError {
                workflow: spec.kind.clone(),
                step: step.title.clone(),
                reason: format!(
                    "field '{}' declares writer `{writer}` and the step's metadata_defaults \
                     project a value into it: only `{writer}` may write that key, and a default \
                     is the protocol writing it at admission",
                    field.name
                ),
            });
        }
        // A signer is the verified gateway session with a required role,
        // not an enrolled host credential. This adds no runner principal.
        if writer == crate::field_writer::SIGNER_WRITER {
            if step.sign_offs_required.is_empty() {
                errs.push(WorkflowLintError {
                    workflow: spec.kind.clone(),
                    step: step.title.clone(),
                    reason: "a signer writer requires at least one sign_offs_required role".into(),
                });
            }
            continue;
        }
        if resolvable.contains(&writer) {
            continue;
        }
        let known = if resolvable.is_empty() {
            "no principal is resolvable yet — the credential door that resolves one adds it to \
             boss_jobs::field_writer::RESOLVABLE_PRINCIPALS in the same car"
                .to_string()
        } else {
            format!(
                "the resolvable principals are {}",
                resolvable
                    .iter()
                    .map(|p| format!("`{p}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        errs.push(WorkflowLintError {
            workflow: spec.kind.clone(),
            step: step.title.clone(),
            reason: format!(
                "field '{}' declares writer `{writer}`, which no credential door resolves, so no \
                 caller could ever write the key{} — {known}",
                field.name,
                if field.required {
                    " and the step could never complete"
                } else {
                    ""
                },
            ),
        });
    }
}

/// `item_keys` describes the elements of an ARRAY field; on any other
/// type it describes nothing, and admission would silently never check
/// it. Refuse the spec instead of storing a shape nobody reads.
fn check_item_keys_name_an_array(
    spec: &WorkflowSpec,
    step: &StepSpec,
    errs: &mut Vec<WorkflowLintError>,
) {
    for field in &step.fields {
        if !field.item_keys.is_empty() && field.field_type != "array" {
            errs.push(WorkflowLintError {
                workflow: spec.kind.clone(),
                step: step.title.clone(),
                reason: format!(
                    "field '{}' declares item_keys {:?} but is a '{}', not an array — \
                     item_keys describes array elements and would never be checked",
                    field.name, field.item_keys, field.field_type
                ),
            });
        }
        // The inline value bound (design 26a89f11) describes elements
        // too, and on a non-array would be stored and never held.
        if let Some(max) = field.item_value_max_bytes
            && field.field_type != "array"
        {
            errs.push(WorkflowLintError {
                workflow: spec.kind.clone(),
                step: step.title.clone(),
                reason: format!(
                    "field '{}' declares item_value_max_bytes = {max} but is a '{}', not an \
                     array — the bound is on element values and would never be checked",
                    field.name, field.field_type
                ),
            });
        }
        // `item_one_of` (design 26a89f11's file_refs arm) is a choice
        // between element keys; every way of stating it that no element
        // could satisfy, or that no check would ever read, is refused.
        if !field.item_one_of.is_empty() {
            let keys = &field.item_one_of;
            let mut reasons = Vec::new();
            if field.field_type != "array" {
                reasons.push(format!(
                    "field '{}' declares item_one_of {keys:?} but is a '{}', not an array — \
                     item_one_of describes array elements and would never be checked",
                    field.name, field.field_type
                ));
            }
            if keys.len() < 2 {
                reasons.push(format!(
                    "field '{}' declares item_one_of {keys:?} — a choice needs at least two \
                     keys; a single required key belongs in item_keys",
                    field.name
                ));
            }
            let also_required: Vec<&String> = keys
                .iter()
                .filter(|k| field.item_keys.contains(k))
                .collect();
            if !also_required.is_empty() {
                reasons.push(format!(
                    "field '{}' names {also_required:?} in both item_keys and item_one_of — a \
                     key cannot be required of every element and exclusive of the others",
                    field.name
                ));
            }
            if keys.iter().enumerate().any(|(i, k)| keys[..i].contains(k)) {
                reasons.push(format!(
                    "field '{}' names a key in item_one_of {keys:?} more than once",
                    field.name
                ));
            }
            errs.extend(reasons.into_iter().map(|reason| WorkflowLintError {
                workflow: spec.kind.clone(),
                step: step.title.clone(),
                reason,
            }));
        }
    }
}

/// `covers` and `binds` each relate two ARRAY fields on ONE step by
/// element anchor — `covers`: every anchor of the covered field must be
/// answered by an element here; `binds` (design 26a89f11): an element
/// here may name anchors of the bound field, and only ones it carries. A
/// relation that names a missing field, a non-array, or itself would be
/// stored and never checked (or checked vacuously); refuse the spec.
fn check_covers_names_an_array_on_the_same_step(
    spec: &WorkflowSpec,
    step: &StepSpec,
    errs: &mut Vec<WorkflowLintError>,
) {
    for field in &step.fields {
        for (relation, target) in [("covers", &field.covers), ("binds", &field.binds)] {
            let Some(target) = target else {
                continue;
            };
            let reason = if field.field_type != "array" {
                Some(format!(
                    "field '{}' declares {relation} = '{target}' but is a '{}', not an array — \
                     {relation} is a relation between element anchors and would never be checked",
                    field.name, field.field_type
                ))
            } else if target == &field.name {
                Some(format!(
                    "field '{}' declares {relation} = itself, which is vacuously true and checks \
                     nothing",
                    field.name
                ))
            } else {
                match step.fields.iter().find(|f| &f.name == target) {
                    None => Some(format!(
                        "field '{}' declares {relation} = '{target}', but this step has no field \
                         of that name — {relation} is checked against a field on the SAME step",
                        field.name
                    )),
                    Some(f) if f.field_type != "array" => Some(format!(
                        "field '{}' declares {relation} = '{target}', which is a '{}', not an \
                         array — there are no element anchors to relate",
                        field.name, f.field_type
                    )),
                    Some(_) => None,
                }
            };
            if let Some(reason) = reason {
                errs.push(WorkflowLintError {
                    workflow: spec.kind.clone(),
                    step: step.title.clone(),
                    reason,
                });
            }
        }
    }
}

/// `optional_when` (design 5415496a Q1; backlog 7c0fd1e3) lifts a
/// required field for explicitly declared values of a sibling enum on the
/// SAME step. Every shape below would be stored and then checked
/// vacuously or never, so the spec is refused: an exception on a field
/// that is not required lifts nothing; one naming itself is circular;
/// one naming a field the step does not declare, or one that is not an
/// enum, could never hold or could hold for any text; an empty set lifts
/// nothing; and a value outside the sibling's enum could never be
/// written, so it reads as an exit the step does not have.
fn check_optional_when_names_a_sibling_enum(
    spec: &WorkflowSpec,
    step: &StepSpec,
    errs: &mut Vec<WorkflowLintError>,
) {
    for field in &step.fields {
        let Some(when) = &field.optional_when else {
            continue;
        };
        let sibling = step.fields.iter().find(|f| f.name == when.field);
        let mut reasons = Vec::new();
        if !field.required {
            reasons.push(format!(
                "field '{}' declares optional_when but is not required — the exception lifts \
                 nothing",
                field.name
            ));
        }
        if when.field == field.name {
            reasons.push(format!(
                "field '{}' declares optional_when on itself — an exception must name a sibling \
                 field",
                field.name
            ));
        } else {
            match sibling {
                None => reasons.push(format!(
                    "field '{}' declares optional_when on '{}', but this step has no field of that \
                     name — the exception is judged against a field on the SAME step",
                    field.name, when.field
                )),
                Some(s) if !s.field_type.contains('|') => reasons.push(format!(
                    "field '{}' declares optional_when on '{}', which is a '{}', not an enum — \
                     the exception names explicit enum values",
                    field.name, when.field, s.field_type
                )),
                Some(s) => {
                    let members: Vec<&str> = s.field_type.split('|').map(str::trim).collect();
                    let outside: Vec<&str> = when
                        .values
                        .iter()
                        .map(String::as_str)
                        .filter(|v| !members.contains(v))
                        .collect();
                    if !outside.is_empty() {
                        reasons.push(format!(
                            "field '{}' declares optional_when values {outside:?} that '{}' \
                             cannot hold — its enum is {members:?}",
                            field.name, when.field
                        ));
                    }
                }
            }
        }
        if when.values.is_empty() {
            reasons.push(format!(
                "field '{}' declares optional_when with no values — the exception lifts nothing",
                field.name
            ));
        }
        errs.extend(reasons.into_iter().map(|reason| WorkflowLintError {
            workflow: spec.kind.clone(),
            step: step.title.clone(),
            reason,
        }));
    }
}

fn is_placeholder_default(field_type: &str, value: &Value) -> bool {
    match (field_type, value) {
        ("date" | "date-time" | "uri", Value::String(s)) => s.is_empty(),
        // An empty string can never be a member of an enum, so on a
        // pipe-shaped type it can only mean "not chosen yet" — the key
        // a fork predicate needs present before the executor picks.
        (t, Value::String(s)) if t.contains('|') => s.is_empty(),
        _ => false,
    }
}

/// Per-field type check shaped for the lint surface. Template tokens
/// (`{subject.id}`, `{day_minus_13}`) stand in for materialize-time
/// values — accept them; the runtime type-checks the expanded value.
fn check_field_value(field_type: &str, value: &Value, field_name: &str) -> Option<String> {
    if let Value::String(s) = value
        && is_template_token(s)
    {
        return None;
    }
    // Unknown declarations are diagnosed once by check_field_types_are_known.
    // Known defaults and runtime completion use the SAME pure value contract.
    if field_type_problem(field_type).is_some()
        || validate_field_type(field_name, field_type, value).is_ok()
    {
        return None;
    }
    Some(format!(
        "metadata_defaults field `{}` value {} does not match declared type `{}`",
        field_name,
        truncate_value(value),
        field_type,
    ))
}

/// True iff the value is a single template token like `{subject.id}`
/// or `{day_minus_13}` — expanded at materialize-time, so the
/// seed-time lint can't type-check it.
fn is_template_token(s: &str) -> bool {
    let s = s.trim();
    if s.len() < 3 || !s.starts_with('{') || !s.ends_with('}') {
        return false;
    }
    let inner = &s[1..s.len() - 1];
    !inner.contains(['{', '}', ' ', '\t', '\n'])
}

/// Render a JSON value short enough to fit in an error message.
fn truncate_value(value: &Value) -> String {
    let s = value.to_string();
    if s.len() > 80 {
        format!("{}…", &s[..77])
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_signer_writer_requires_an_actual_required_role_but_no_runner_principal() {
        let mut spec = crate::registry::WorkflowSpec::platform_seed(
            "signer-fixture",
            "Signer",
            "test",
            vec!["custom".into()],
            vec![crate::registry::StepSpec {
                title: "approve".into(),
                kind: "sign-off".into(),
                ready_when: "true".into(),
                sign_offs_required: vec!["approver".into()],
                fields: vec![boss_core::job::StepField {
                    writer: Some("signer".into()),
                    ..boss_core::job::StepField::new("decision", "string")
                }],
                ..Default::default()
            }],
        );
        let mut errors = Vec::new();
        super::check_writers_are_resolvable(&spec, &spec.steps[0], &[], &mut errors);
        assert!(
            errors.is_empty(),
            "gateway session signer is a different mechanism from enrolled runner principals: {errors:?}"
        );
        spec.steps[0].sign_offs_required.clear();
        super::check_writers_are_resolvable(&spec, &spec.steps[0], &[], &mut errors);
        assert!(
            !errors.is_empty(),
            "no required role means no possible signer"
        );
    }
    use super::*;
    use crate::registry::{StepSpec, Terminal};
    use serde_json::json;

    /// Minimal viable two-step Workflow: a trigger that flows into a
    /// terminal. Passes all phases.
    fn viable_spec(kind: &str) -> WorkflowSpec {
        WorkflowSpec::platform_seed(
            kind,
            kind,
            "test",
            vec!["asset".into()],
            vec![
                StepSpec {
                    title: "start".into(),
                    kind: "trigger".into(),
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

    #[test]
    fn minimal_viable_jobkind_passes() {
        let reg = StepRegistry::v1();
        assert!(validate_workflow(&viable_spec("ok"), &reg).is_empty());
    }

    #[test]
    fn publication_validates_declared_admission_tag_kinds() {
        let registry = StepRegistry::v1();
        let mut spec = viable_spec("tag-requirements-fixture");
        spec.steps[1].title = "check-priority-and-tags".into();
        assert_eq!(gate_active(&spec), Ok(()));

        spec.metadata = json!({"required_admission_tag_kinds": ["area", "source-lane"]});
        assert_eq!(gate_active(&spec), Ok(()));
        assert!(new_durable_declaration_problems(&spec).is_empty());

        for invalid in [
            json!("area"),
            json!([]),
            json!(["unregistered-fixture"]),
            json!(["area", 1]),
            json!(["area", "area"]),
            json!(null),
        ] {
            spec.metadata["required_admission_tag_kinds"] = invalid.clone();
            for problems in [
                validate_workflow(&spec, &registry),
                gate_active_at(&spec, &[]).expect_err("invalid tag declaration"),
                new_durable_declaration_problems(&spec),
            ] {
                assert_eq!(problems.len(), 1, "{invalid}: {problems:?}");
                assert!(
                    problems[0].reason.contains("required_admission_tag_kinds"),
                    "{invalid}: {problems:?}"
                );
            }
            assert_eq!(gate_viability_at(&spec, None), Ok(()));
        }
    }

    #[test]
    fn publication_refuses_a_fold_declaration_no_return_can_read() {
        let mut spec = viable_spec("fold-fixture");
        spec.metadata = json!({ "fold_duplicates": true });
        for problems in [
            validate_workflow(&spec, &StepRegistry::v1()),
            gate_active_at(&spec, &[]).expect_err("no step names the match"),
            new_durable_declaration_problems(&spec),
        ] {
            assert_eq!(problems.len(), 1, "{problems:?}");
            assert!(problems[0].reason.contains("find-duplicate"));
        }
        spec.steps[1].ready_when = "steps.find-duplicate.done".into();
        spec.steps.push(StepSpec {
            title: "find-duplicate".into(),
            kind: "task".into(),
            ready_when: "steps.start.done".into(),
            ..Default::default()
        });
        assert_eq!(gate_active(&spec), Ok(()));
        assert!(new_durable_declaration_problems(&spec).is_empty());
    }

    #[test]
    fn a_workflow_default_cannot_supply_parent_route_wait_evidence() {
        let mut spec = viable_spec("returning-frame");
        spec.steps[1].metadata_defaults = json!({"held_for_parent_route": null});

        let problems = validate_workflow(&spec, &StepRegistry::v1());
        assert!(
            problems
                .iter()
                .any(|problem| problem.reason.contains("held_for_parent_route")),
            "{problems:?}"
        );
    }

    #[test]
    fn publishing_reserves_scratch_against_durable_bindings() {
        for field in ["immutable_fields", "guarded_fields"] {
            let mut spec = viable_spec("scratch-binding");
            spec.metadata_schema = json!({(field): ["scratch.checkpoint"]});
            for problems in [gate_active(&spec), gate_active_at(&spec, &[])] {
                let problems = problems.expect_err("a durable declaration in scratch must fail");
                assert_eq!(problems.len(), 1, "{problems:?}");
                assert!(problems[0].reason.contains(field), "{problems:?}");
                assert!(
                    problems[0].reason.contains("scratch.checkpoint"),
                    "{problems:?}"
                );
            }
            assert!(validate_workflow(&spec, &StepRegistry::v1()).is_empty());

            spec.metadata_schema = json!({(field): ["scratch", "notes.scratch.checkpoint"]});
            assert_eq!(gate_active(&spec), Ok(()));
            assert_eq!(gate_active_at(&spec, &[]), Ok(()));
        }
    }

    #[test]
    fn non_empty_string_defaults_share_the_runtime_scalar_contract() {
        use boss_core::job::StepField;
        let reg = StepRegistry::v1();
        let mut spec = viable_spec("nonblank-defaults");
        spec.steps[1].fields = vec![StepField::new("proposal", "non-empty-string")];
        for value in [
            "public proposal",
            " \tpublic\r\nproposal\u{2003}",
            "{subject.id}",
        ] {
            spec.steps[1].metadata_defaults = json!({"proposal":value});
            let errors = validate_workflow(&spec, &reg);
            assert!(errors.is_empty(), "{value:?}: {errors:?}");
        }
        for value in [
            json!(null),
            json!(42),
            json!(""),
            json!(" \t\r\n"),
            json!("\u{2003}\u{a0}"),
        ] {
            spec.steps[1].metadata_defaults = json!({"proposal":value});
            let errors = validate_workflow(&spec, &reg);
            assert!(
                errors.iter().any(|e| e.reason.contains("metadata_defaults")
                    && e.reason.contains("non-empty-string")),
                "{errors:?}"
            );
        }
    }

    #[test]
    fn original_string_defaults_and_unknown_type_diagnostics_stay_unchanged() {
        use boss_core::job::StepField;
        let reg = StepRegistry::v1();
        let mut spec = viable_spec("original-string-defaults");
        spec.steps[1].fields = vec![StepField::new("proposal", "string")];
        for value in ["", " \t\r\n", "\u{2003}\u{a0}", "{subject.id}"] {
            spec.steps[1].metadata_defaults = json!({"proposal":value});
            assert!(validate_workflow(&spec, &reg).is_empty());
        }
        spec.steps[1].fields[0].field_type = "strng".into();
        spec.steps[1].metadata_defaults = json!({"proposal":42});
        let errors = validate_workflow(&spec, &reg);
        assert_eq!(
            errors
                .iter()
                .filter(|e| e.reason.contains("not a field type"))
                .count(),
            1
        );
        assert!(
            !errors
                .iter()
                .any(|e| e.reason.contains("metadata_defaults"))
        );
    }

    // Phase 7 — a step declares its audience ONCE (f5ebd2e1 car 1).

    fn with_audience(
        audience: crate::audience::Audience,
        authority_role: Option<&str>,
    ) -> WorkflowSpec {
        let mut spec = viable_spec("audience");
        spec.steps[1].audience = Some(audience);
        spec.steps[1].authority_role = authority_role.map(String::from);
        spec
    }

    #[test]
    fn an_audience_alone_or_agreeing_with_the_legacy_key_is_viable() {
        use crate::audience::Audience;
        let reg = StepRegistry::v1();
        let alone = with_audience(Audience::Role("platform-admin".into()), None);
        assert!(validate_workflow(&alone, &reg).is_empty());
        // The expand phase: the loader writes the projection beside the
        // declaration, and a row carrying both AGREEING is the expected
        // state of every migrated protocol.
        let agreeing = with_audience(
            Audience::Role("platform-admin".into()),
            Some("platform-admin"),
        );
        assert!(validate_workflow(&agreeing, &reg).is_empty());
        let person = with_audience(Audience::Individual("emp-david".into()), None);
        assert!(validate_workflow(&person, &reg).is_empty());
        let station = with_audience(Audience::Station("design-review".into()), None);
        assert!(validate_workflow(&station, &reg).is_empty());
        // Bound to the packet's field (65396fb4): names no one on the
        // row by design, and admission holds the packet to naming one.
        let bound = with_audience(Audience::Individual("{metadata.decider}".into()), None);
        assert!(validate_workflow(&bound, &reg).is_empty());
    }

    #[test]
    fn a_step_that_declares_its_audience_twice_and_disagrees_is_refused() {
        use crate::audience::Audience;
        let reg = StepRegistry::v1();
        let spec = with_audience(Audience::Role("platform-admin".into()), Some("bookkeeper"));
        let errs = validate_workflow(&spec, &reg);
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert_eq!(errs[0].step, "finish");
        assert!(errs[0].reason.contains("bookkeeper"), "{}", errs[0].reason);
        assert!(
            errs[0].reason.contains("platform-admin"),
            "{}",
            errs[0].reason
        );
        // An individual audience derives NO role, so a legacy role beside
        // it is a second declaration too.
        let spec = with_audience(
            Audience::Individual("emp-david".into()),
            Some("platform-admin"),
        );
        let errs = validate_workflow(&spec, &reg);
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert_eq!(errs[0].step, "finish");
    }

    /// Backlog 439ad3ed (2): `individual = ""` names nobody, so no reader
    /// derives a holder from it, and the refusal says so rather than
    /// offering `individual` as the shape to declare.
    #[test]
    fn a_person_audience_that_names_nobody_is_refused() {
        use crate::audience::Audience;
        let reg = StepRegistry::v1();
        for blank in ["", " "] {
            let spec = with_audience(Audience::Individual(blank.into()), None);
            let errs = validate_workflow(&spec, &reg);
            assert_eq!(errs.len(), 1, "{blank:?}: {errs:?}");
            assert_eq!(errs[0].step, "finish");
            assert!(
                errs[0].reason.contains("names nobody"),
                "{}",
                errs[0].reason
            );
        }
    }

    /// Backlog e9bb77b3: with the roster in hand, a station audience must
    /// name an ACTIVE station, by name or by tree id — the two spellings
    /// `station_queue::addressed_here` reads. Station-blind
    /// `validate_workflow` above admits all three; the door does not.
    #[test]
    fn at_a_door_holding_the_roster_a_station_audience_names_an_active_station() {
        use crate::audience::Audience;
        let rows = crate::seed_loader::load_stations(crate::station_seed::platform_stations_path())
            .expect("the platform station bundle parses");
        let review = rows
            .iter()
            .find(|s| s.name == "design-review")
            .expect("the bundle declares design-review")
            .clone();
        let by_name = with_audience(Audience::Station("design-review".into()), None);
        assert_eq!(gate_active_at(&by_name, &rows), Ok(()));
        if let Some(id) = review.id.clone() {
            let by_id = with_audience(Audience::Station(id), None);
            assert_eq!(gate_active_at(&by_id, &rows), Ok(()));
        }

        let missing = with_audience(Audience::Station("marketing".into()), None);
        assert!(validate_workflow(&missing, &StepRegistry::v1()).is_empty());
        let errs = gate_active_at(&missing, &rows).expect_err("no marketing station");
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert_eq!(errs[0].step, "finish");
        assert!(errs[0].reason.contains("`marketing`"), "{}", errs[0].reason);

        // A retired row is history, not a station a queue is drawn from.
        let mut retired = review;
        retired.status = crate::registry::WorkflowStatus::Retired;
        assert!(gate_active_at(&by_name, &[retired]).is_err());
    }

    #[test]
    fn an_audience_no_reader_derives_from_yet_is_refused() {
        use crate::audience::Audience;
        let reg = StepRegistry::v1();
        let spec = with_audience(Audience::Department("it".into()), None);
        let errs = validate_workflow(&spec, &reg);
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert_eq!(errs[0].step, "finish");
        assert!(errs[0].reason.contains("department"), "{}", errs[0].reason);
        assert!(errs[0].reason.contains("f5ebd2e1"), "{}", errs[0].reason);
    }

    #[test]
    fn human_presentation_is_required_by_the_canonical_declaration() {
        for flag in [json!(true), json!(" TRUE ")] {
            let mut spec = viable_spec("human-presentation");
            spec.steps[1].metadata_defaults = json!({"human_only": flag});
            let errors = validate_workflow(&spec, &StepRegistry::v1());
            assert!(
                errors
                    .iter()
                    .any(|e| e.reason.contains("human_presentation")),
                "{errors:?}"
            );
            let presentation = json!({"ask":"Approve this change", "why_person":"Your authorization is required", "action":"Review and sign", "after":"The change can proceed", "evidence":"current-step"});
            spec.steps[1].metadata_defaults["human_presentation"] = presentation.clone();
            assert!(gate_active(&spec).is_ok());
            for field in ["ask", "why_person", "action", "after", "evidence"] {
                for invalid in [json!(null), json!("  "), json!(27)] {
                    spec.steps[1].metadata_defaults["human_presentation"] = presentation.clone();
                    spec.steps[1].metadata_defaults["human_presentation"][field] = invalid;
                    assert!(gate_active(&spec).is_err(), "{field}");
                }
            }
            spec.steps[1].metadata_defaults["human_presentation"] = presentation;
            spec.steps[1].metadata_defaults["human_presentation"]["evidence"] =
                json!("javascript:alert(1)");
            assert!(gate_active(&spec).is_err());
        }
        assert!(gate_active(&viable_spec("not-declared-human")).is_ok());
    }

    // Phase 8 — an agent block names a priced model and a positive
    // budget (c87fb59b car 1, 028891cf).
    fn with_agent(agent: crate::agent_spec::AgentSpec) -> WorkflowSpec {
        let mut spec = viable_spec("agent");
        spec.steps[1].agent = Some(agent);
        spec
    }

    fn builder() -> crate::agent_spec::AgentSpec {
        crate::agent_spec::AgentSpec {
            executor_provenance: Default::default(),
            profile: "builder".into(),
            model: "opus-5[1m]".into(),
            budget_usd: 5.0,
            effort: crate::agent_spec::Effort::High,
        }
    }

    #[test]
    fn workflow_review_eligibility_is_projected_only_from_the_authored_field() {
        let mut authored = serde_json::to_value(viable_spec(crate::regions::CAR_KIND)).unwrap();
        authored["steps"][1]["title"] = json!("review");
        authored["steps"][1]["agent"] = serde_json::to_value(crate::agent_spec::AgentSpec {
            profile: "reviewer".into(),
            ..builder()
        })
        .unwrap();
        authored["steps"][1]["eligibility"] = json!(["not-latest-editor"]);
        let spec: WorkflowSpec = serde_json::from_value(authored.clone()).unwrap();
        let projected =
            crate::registry::merge_metadata(&json!({"eligibility": ["invented"]}), &spec.steps[1]);
        assert_eq!(
            projected.get("eligibility"),
            Some(&json!(["not-latest-editor"]))
        );
        let mut undeclared = projected.clone();
        undeclared.as_object_mut().unwrap().remove("eligibility");
        assert_eq!(
            crate::step_metadata_write::protocol_keys_changed(&projected, &undeclared),
            ["eligibility"]
        );
        let mut review = boss_core::job::Step::new(Default::default(), "task", "review", 1);
        review.metadata = json!({"eligibility": projected["eligibility"]});
        assert!(crate::eligibility::is_review(&review));
        authored["steps"][1]["eligibility"] = json!(["not-implemented"]);
        assert!(serde_json::from_value::<WorkflowSpec>(authored).is_err());
    }

    #[test]
    fn workflow_review_eligibility_requires_an_existing_review_judge() {
        let mut authored = serde_json::to_value(viable_spec("example")).unwrap();
        authored["steps"][1]["eligibility"] = json!(["not-latest-editor"]);
        let spec: WorkflowSpec = serde_json::from_value(authored).unwrap();
        assert!(
            validate_workflow(&spec, &StepRegistry::v1())
                .iter()
                .any(|problem| problem.reason.contains("eligibility"))
        );
    }

    /// A car's `release` step may declare `not-the-reviewer` beside
    /// `not-latest-editor` (design efb0e44d D1/D4, the declaration car 4's
    /// release step carries). Nowhere else, and never alone: a review
    /// cannot exclude its own reviewer, and a release that admitted the
    /// latest editor would widen who may release.
    #[test]
    fn not_the_reviewer_is_declared_only_on_a_cars_release_beside_the_editor_rule() {
        let eligibility_problems = |kind: &str, title: &str, predicates: Value| {
            let mut authored = serde_json::to_value(viable_spec(kind)).unwrap();
            authored["steps"][1]["title"] = json!(title);
            authored["steps"][1]["eligibility"] = predicates;
            let spec: WorkflowSpec = serde_json::from_value(authored).unwrap();
            validate_workflow(&spec, &StepRegistry::v1())
                .into_iter()
                .filter(|problem| problem.reason.contains("eligibility"))
                .count()
        };
        let car = crate::regions::CAR_KIND;
        let both = json!(["not-latest-editor", "not-the-reviewer"]);
        assert_eq!(eligibility_problems(car, "release", both.clone()), 0);
        assert_eq!(
            eligibility_problems(
                car,
                "release",
                json!(["not-the-reviewer", "not-latest-editor"])
            ),
            0
        );
        for (kind, title, predicates) in [
            (car, "release", json!(["not-the-reviewer"])),
            (car, "release", json!(["not-latest-editor"])),
            (
                car,
                "release",
                json!(["not-the-reviewer", "not-the-reviewer"]),
            ),
            (car, "review", both.clone()),
            (car, "finish", both.clone()),
            ("example", "release", both.clone()),
        ] {
            assert_eq!(
                eligibility_problems(kind, title, predicates.clone()),
                1,
                "{kind} {title} {predicates}"
            );
        }
    }

    #[test]
    fn workflow_review_eligibility_round_trips_through_the_row_loader() {
        let source = include_str!("../../../../infra/platform/workflows/ship-a-change.toml");
        let configured = source.replacen(
            "title = \"review\"",
            "title = \"review\"\neligibility = [\"not-latest-editor\"]",
            1,
        );
        let specs = crate::seed_loader::parse_workflows(&configured, "platform", "<test>").unwrap();
        let spec = serde_json::to_value(&specs[0]).unwrap();
        let review = spec["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|step| step["title"] == "review")
            .unwrap();
        assert_eq!(review["eligibility"], json!(["not-latest-editor"]));
        let unsupported = configured.replace("not-latest-editor", "not-the-reviewer");
        assert!(crate::seed_loader::parse_workflows(&unsupported, "platform", "<test>").is_err());
    }

    #[test]
    fn workflow_review_eligibility_cannot_be_removed_by_an_unsigned_publish() {
        let original = viable_spec(crate::regions::CAR_KIND);
        let mut authored = serde_json::to_value(&original).unwrap();
        authored["steps"][1]["eligibility"] = json!(["not-latest-editor"]);
        let baseline: WorkflowSpec = serde_json::from_value(authored).unwrap();
        let kind = &baseline.kind;
        assert!(crate::publish_passkey::judge(kind, &[], &baseline, Ok(&[]), None).is_ok());
        assert!(
            crate::publish_passkey::judge(
                kind,
                std::slice::from_ref(&baseline),
                &baseline,
                Ok(&[]),
                None
            )
            .is_ok()
        );
        let mut renamed = baseline.clone();
        renamed.steps[1].title = "another-review".into();
        for reduced in [original, renamed] {
            let active = std::slice::from_ref(&baseline);
            let err =
                crate::publish_passkey::judge(kind, active, &reduced, Ok(&[]), None).unwrap_err();
            assert!(err.to_string().contains("eligibility"), "{err}");
            let mut signed = crate::publish_passkey::Signed {
                packet: "test-approval".into(),
                by: "test-approver".into(),
                at: "test-time".into(),
                live_version: baseline.version.to_string(),
                spec: baseline.clone(),
            };
            assert!(
                crate::publish_passkey::judge(kind, active, &reduced, Ok(&[]), Some(&signed))
                    .is_err()
            );
            signed.spec = reduced.clone();
            assert!(
                crate::publish_passkey::judge(kind, active, &reduced, Ok(&[]), Some(&signed))
                    .is_ok()
            );
        }
    }

    #[test]
    fn an_agent_block_on_a_priced_model_is_viable() {
        let reg = StepRegistry::v1();
        let errs = validate_workflow(&with_agent(builder()), &reg);
        assert!(errs.is_empty(), "{errs:?}");
        // And the publish gate — the one every ACTIVE write runs —
        // admits it, the same call `_validate` and the seed use.
        assert!(gate_active(&with_agent(builder())).is_ok());
    }

    #[test]
    fn an_agent_block_naming_an_unpriced_model_is_refused_naming_the_priced_ones() {
        let reg = StepRegistry::v1();
        let spec = with_agent(crate::agent_spec::AgentSpec {
            model: "claude-opus-5".into(),
            ..builder()
        });
        let errs = validate_workflow(&spec, &reg);
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert_eq!(errs[0].step, "finish");
        assert!(
            errs[0].reason.contains("`claude-opus-5`"),
            "{}",
            errs[0].reason
        );
        assert!(errs[0].reason.contains("opus-5[1m]"), "{}", errs[0].reason);
        assert!(errs[0].reason.contains("sonnet-5"), "{}", errs[0].reason);
        assert!(gate_active(&spec).is_err());
    }

    #[test]
    fn an_agent_block_with_a_non_positive_budget_is_refused() {
        let reg = StepRegistry::v1();
        for budget in [0.0, -5.0] {
            let spec = with_agent(crate::agent_spec::AgentSpec {
                budget_usd: budget,
                ..builder()
            });
            let errs = validate_workflow(&spec, &reg);
            assert_eq!(errs.len(), 1, "{budget}: {errs:?}");
            assert!(errs[0].reason.contains("budget_usd"), "{}", errs[0].reason);
        }
    }

    /// A step that requires a person and declares how an agent runs it
    /// carries two answers to "who executes this"; refuse it the way
    /// two audiences are refused.
    #[test]
    fn an_agent_block_on_a_human_only_step_is_refused() {
        let reg = StepRegistry::v1();
        let mut spec = with_agent(builder());
        let human = json!({ "human_only": true, "human_presentation": {
            "ask":"Review this request", "why_person":"Independent authorization",
            "action":"Review and sign", "after":"Work may proceed", "evidence":"current-step"
        }});
        spec.steps[1].metadata_defaults = human.clone();
        let errs = validate_workflow(&spec, &reg);
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].reason.contains("human_only"), "{}", errs[0].reason);
        // The `false` the retro bundles write is not a declaration of
        // human-only — and with the block present it is the coherent
        // pair the other direction below demands.
        spec.steps[1].metadata_defaults = json!({ "human_only": false });
        assert!(validate_workflow(&spec, &reg).is_empty());
        // Both spellings the live registry carries.
        spec.steps[1].metadata_defaults = human;
        spec.steps[1].metadata_defaults["human_only"] = json!("true");
        assert_eq!(validate_workflow(&spec, &reg).len(), 1);
    }

    /// The other direction of the same fact (backlog bf7cebc2): a step
    /// that says an agent may run it and funds no agent is refused at
    /// publish, because `boss dispatch` refuses it at the door — which
    /// is how 47 page-audit packets came to sit undispatchable.
    #[test]
    fn a_step_declaring_human_only_false_with_no_agent_block_is_refused() {
        let reg = StepRegistry::v1();
        for value in [json!(false), json!("false"), json!("FALSE")] {
            let mut spec = viable_spec("agent");
            spec.steps[1].metadata_defaults = json!({ "human_only": value });
            let errs = validate_workflow(&spec, &reg);
            assert_eq!(errs.len(), 1, "{value}: {errs:?}");
            assert_eq!(errs[0].step, "finish");
            assert!(errs[0].reason.contains("human_only"), "{}", errs[0].reason);
            assert!(errs[0].reason.contains("agent"), "{}", errs[0].reason);
            // The refusal names the fix in the row's own syntax, so the
            // author does not go re-derive it.
            assert!(errs[0].reason.contains("budget_usd"), "{}", errs[0].reason);
            // And the publish gate every ACTIVE write runs refuses it.
            assert!(gate_active(&spec).is_err(), "{value}");
        }
    }

    /// ...and silence is not the claim. Almost every step in the bundle
    /// says nothing about `human_only`; a lint that demanded a block of
    /// all of them could not be introduced without exceptions.
    #[test]
    fn a_step_that_says_nothing_about_human_only_needs_no_agent_block() {
        let reg = StepRegistry::v1();
        for defaults in [
            json!({}),
            json!({ "human_only": null }),
            json!({ "authority_role": "platform-admin" }),
        ] {
            let mut spec = viable_spec("agent");
            spec.steps[1].metadata_defaults = defaults.clone();
            assert!(
                validate_workflow(&spec, &reg).is_empty(),
                "{defaults}: {:?}",
                validate_workflow(&spec, &reg)
            );
        }
    }

    /// The coherent pair passes: the claim and the funding together.
    #[test]
    fn human_only_false_beside_an_agent_block_is_viable() {
        let reg = StepRegistry::v1();
        let mut spec = with_agent(builder());
        spec.steps[1].metadata_defaults = json!({ "human_only": false });
        assert!(validate_workflow(&spec, &reg).is_empty());
        assert!(gate_active(&spec).is_ok());
    }

    #[test]
    fn item_keys_on_a_non_array_field_is_refused() {
        // `item_keys` is the registry stating an element shape. On a
        // string field there are no elements, so the declaration
        // would be stored and never checked — the exact "prose that
        // cannot enforce" a shape declaration exists to replace.
        let reg = StepRegistry::v1();
        let field = |field_type: &str| boss_core::job::StepField {
            required: true,
            filled_by: boss_core::job::FilledBy::Filer,
            item_keys: vec!["anchor".into(), "title".into()],
            ..boss_core::job::StepField::new("questions", field_type)
        };
        let spec_with = |field_type: &str| {
            WorkflowSpec::platform_seed(
                "doc",
                "doc",
                "test",
                vec!["custom".into()],
                vec![
                    StepSpec {
                        title: "drafted".into(),
                        kind: "trigger".into(),
                        ready_when: "true".into(),
                        metadata_defaults: serde_json::json!({
                            "trigger_kind": "operator", "trigger_name": "t"
                        }),
                        ..Default::default()
                    },
                    StepSpec {
                        title: "review".into(),
                        kind: "task".into(),
                        ready_when: "steps.drafted.done".into(),
                        fields: vec![field(field_type)],
                        terminal: Some(Terminal {
                            outcome: "published".into(),
                        }),
                        ..Default::default()
                    },
                ],
            )
        };
        let errs = validate_workflow(&spec_with("string"), &reg);
        assert!(
            errs.iter()
                .any(|e| e.step == "review" && e.reason.contains("item_keys")),
            "a string field with item_keys is refused by name: {errs:?}"
        );
        let errs = validate_workflow(&spec_with("array"), &reg);
        assert!(
            !errs.iter().any(|e| e.reason.contains("item_keys")),
            "an array field with item_keys is the intended shape: {errs:?}"
        );
    }

    /// Backlog fcae2bfa: nothing refused a field type the validator
    /// cannot run, so emergency-merge v1 published `receipt_verdict`
    /// typed `green` and every value completed that required field. An
    /// unknown type is refused at publish, naming the step, the field
    /// and the grammar; a pipe enum of the same word passes.
    #[test]
    fn an_unknown_field_type_is_refused_at_publish() {
        let reg = StepRegistry::v1();
        let spec_with = |field_type: &str| {
            let mut spec = viable_spec("em");
            spec.steps[1].fields = vec![boss_core::job::StepField {
                required: true,
                ..boss_core::job::StepField::new("receipt_verdict", field_type)
            }];
            spec
        };
        let errs = validate_workflow(&spec_with("green"), &reg);
        assert!(
            errs.iter().any(|e| e.step == "finish"
                && e.reason.contains("receipt_verdict")
                && e.reason.contains("'green' is not a field type")),
            "{errs:?}"
        );
        assert!(gate_active(&spec_with("green")).is_err());
        let errs = validate_workflow(&spec_with("green|failed|refused"), &reg);
        assert!(errs.is_empty(), "{errs:?}");
    }

    /// Backlog 6c9183de, review S4 of car 1e603cfd (2026-09-26): a
    /// declared writer is satisfied only by a credential a server door
    /// resolved, so a writer no door resolves — a typo, an empty string,
    /// or `runner:ops` before its credential door is mounted — locks the
    /// key against every caller, and a required one wedges the step's
    /// completion. Refused at publish, naming the step, the field and
    /// the writer; a writer the resolvable list names passes.
    #[test]
    fn a_writer_no_credential_door_resolves_is_refused_at_publish() {
        let reg = StepRegistry::v1();
        let spec_with = |writer: &str| {
            let mut spec = viable_spec("carry");
            spec.steps[1].fields = vec![boss_core::job::StepField {
                required: true,
                writer: Some(writer.into()),
                ..boss_core::job::StepField::new("plan", "string")
            }];
            spec
        };
        // Until row E (2026-10-10) no door resolved any principal, so the
        // design's own `runner:ops` was refused too; it is resolvable now
        // and passes, while a typo, an empty string or a blank never do.
        for writer in ["runner:osp", "", "  "] {
            let errs = validate_workflow(&spec_with(writer), &reg);
            assert!(
                errs.iter().any(|e| e.step == "finish"
                    && e.reason.contains("'plan'")
                    && e.reason.contains("writer")),
                "{writer:?}: {errs:?}"
            );
            assert!(gate_active(&spec_with(writer)).is_err(), "{writer:?}");
        }
        assert!(
            validate_workflow(&spec_with("runner:ops"), &reg).is_empty(),
            "the resolvable principal passes the live list"
        );
        // The rule reads the list it is handed, so the day a door
        // resolves `runner:ops` the same declaration passes, and a typo
        // of it still does not.
        let mut errs = Vec::new();
        check_writers_are_resolvable(
            &spec_with("runner:ops"),
            &spec_with("runner:ops").steps[1],
            &["runner:ops"],
            &mut errs,
        );
        assert!(errs.is_empty(), "{errs:?}");
        check_writers_are_resolvable(
            &spec_with("runner:osp"),
            &spec_with("runner:osp").steps[1],
            &["runner:ops"],
            &mut errs,
        );
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].reason.contains("`runner:ops`"), "{errs:?}");
        // A field with no declared writer is untouched by the rule.
        let mut plain = spec_with("runner:ops");
        plain.steps[1].fields[0].writer = None;
        assert!(validate_workflow(&plain, &reg).is_empty());

        // THE PROTOCOL IS NOT THE DECLARED WRITER (backlog 6c9183de,
        // review S1): a default projected into a reserved key is the row
        // writing it — at admission, and into a step a re-pin inserts —
        // so a resolvable writer whose key the step also defaults is
        // refused, naming the key.
        let mut defaulted = spec_with("runner:ops");
        defaulted.steps[1].metadata_defaults = serde_json::json!({ "plan": "PLAN wipe" });
        let mut errs = Vec::new();
        check_writers_are_resolvable(&defaulted, &defaulted.steps[1], &["runner:ops"], &mut errs);
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0].reason.contains("'plan'") && errs[0].reason.contains("metadata_defaults"),
            "{errs:?}"
        );
    }

    #[test]
    fn a_credential_executor_uses_the_same_resolvable_principals_and_refuses_default_injection() {
        let mut spec = viable_spec("execute");
        spec.steps[1].executor = Some("runner:ops".into());
        let mut errs = Vec::new();
        check_writers_are_resolvable(&spec, &spec.steps[1], &["runner:ops"], &mut errs);
        assert!(errs.is_empty(), "{errs:?}");
        spec.steps[1].metadata_defaults[crate::credential_executor::KEY] =
            serde_json::json!("other");
        check_writers_are_resolvable(&spec, &spec.steps[1], &["runner:ops"], &mut errs);
        assert!(
            errs.iter()
                .any(|e| e.reason.contains("never a metadata default")),
            "{errs:?}"
        );
    }

    #[test]
    fn a_slice_contract_is_strictly_opt_in_and_cannot_default_a_qualification() {
        let mut spec = viable_spec("slice-contract");
        let reg = StepRegistry::v1();
        assert!(validate_workflow(&spec, &reg).is_empty());
        spec.steps[1].metadata_defaults =
            serde_json::json!({"claim_contract":"qualified-slice-v1"});
        assert!(validate_workflow(&spec, &reg).is_empty());
        for defaults in [
            serde_json::json!({"claim_contract":null}),
            serde_json::json!({"claim_contract":"other"}),
            serde_json::json!({"slice_qualification":{"generation":1}}),
        ] {
            spec.steps[1].metadata_defaults = defaults;
            assert!(
                validate_workflow(&spec, &reg)
                    .iter()
                    .any(|e| e.reason.contains("claim_contract")
                        || e.reason.contains("slice_qualification"))
            );
        }
    }

    /// Factory taxonomy M3 (item 0a78f8f8): `executor` also names an
    /// executor KIND — `role:`, `model:` or `equipment:` — and such a
    /// declaration is not a credential principal, so the resolvable
    /// list does not judge it (the declaration lint in `pools` does,
    /// against the registries that declare each). A kind prefix with
    /// nothing after it is refused here, at every publish, because no
    /// registry could ever declare it.
    #[test]
    fn an_executor_kind_is_not_judged_as_a_credential_principal() {
        let reg = StepRegistry::v1();
        for declared in ["role:platform-admin", "model:opus", "equipment:gates"] {
            let mut spec = viable_spec("execute");
            spec.steps[1].executor = Some(declared.into());
            let errs = validate_workflow(&spec, &reg);
            assert!(errs.is_empty(), "{declared}: {errs:?}");
        }
        for malformed in ["role:", "model: opus", "equipment:"] {
            let mut spec = viable_spec("execute");
            spec.steps[1].executor = Some(malformed.into());
            let errs = validate_workflow(&spec, &reg);
            assert!(
                errs.iter()
                    .any(|e| e.step == "finish" && e.reason.contains(malformed)),
                "{malformed:?}: {errs:?}"
            );
        }
        // A principal is still a principal: a typo of one stays refused.
        let mut spec = viable_spec("execute");
        spec.steps[1].executor = Some("runner:osp".into());
        assert!(!validate_workflow(&spec, &reg).is_empty());
    }

    /// `optional_when` (design 5415496a Q1) must name a sibling enum on
    /// the same step and only values it can hold, on a required field;
    /// each way it can fail to is refused by name, and the intended
    /// shape — draft-design's — passes.
    #[test]
    fn optional_when_must_name_declared_values_of_a_sibling_enum() {
        let reg = StepRegistry::v1();
        let field = |name: &str, field_type: &str| boss_core::job::StepField {
            required: false,
            ..boss_core::job::StepField::new(name, field_type)
        };
        let excepted = |required: bool, on: &str, values: &[&str]| boss_core::job::StepField {
            required,
            optional_when: Some(boss_core::job::OptionalWhen {
                field: on.into(),
                values: values.iter().map(|v| v.to_string()).collect(),
            }),
            ..boss_core::job::StepField::new("design_id", "string")
        };
        let spec_with = |fields: Vec<boss_core::job::StepField>| {
            WorkflowSpec::platform_seed(
                "item",
                "item",
                "test",
                vec!["custom".into()],
                vec![
                    StepSpec {
                        title: "filed".into(),
                        kind: "trigger".into(),
                        ready_when: "true".into(),
                        metadata_defaults: serde_json::json!({
                            "trigger_kind": "operator", "trigger_name": "t"
                        }),
                        ..Default::default()
                    },
                    StepSpec {
                        title: "draft".into(),
                        kind: "task".into(),
                        ready_when: "steps.filed.done".into(),
                        fields,
                        terminal: Some(Terminal {
                            outcome: "drafted".into(),
                        }),
                        ..Default::default()
                    },
                ],
            )
        };
        let errs = |fields| {
            validate_workflow(&spec_with(fields), &reg)
                .into_iter()
                .filter(|e| e.reason.contains("optional_when"))
                .map(|e| e.reason)
                .collect::<Vec<_>>()
        };
        let enum_sibling = || field("disposition", "duplicate|filed|recorded|stale|decline");

        assert!(
            errs(vec![
                excepted(true, "disposition", &["stale", "decline"]),
                enum_sibling()
            ])
            .is_empty(),
            "the intended shape passes"
        );
        let e = errs(vec![
            excepted(false, "disposition", &["stale"]),
            enum_sibling(),
        ]);
        assert!(e.iter().any(|r| r.contains("not required")), "{e:?}");
        let e = errs(vec![
            excepted(true, "design_id", &["stale"]),
            enum_sibling(),
        ]);
        assert!(e.iter().any(|r| r.contains("on itself")), "{e:?}");
        let e = errs(vec![excepted(true, "disposition", &["stale"])]);
        assert!(
            e.iter().any(|r| r.contains("no field of that name")),
            "{e:?}"
        );
        let e = errs(vec![
            excepted(true, "disposition", &["stale"]),
            field("disposition", "string"),
        ]);
        assert!(e.iter().any(|r| r.contains("not an enum")), "{e:?}");
        let e = errs(vec![
            excepted(true, "disposition", &["stael"]),
            enum_sibling(),
        ]);
        assert!(
            e.iter()
                .any(|r| r.contains("\"stael\"") && r.contains("cannot hold")),
            "{e:?}"
        );
        let e = errs(vec![excepted(true, "disposition", &[]), enum_sibling()]);
        assert!(e.iter().any(|r| r.contains("no values")), "{e:?}");
    }

    /// `covers` must relate two array fields on the same step; each way
    /// it can fail to is refused by name, and the intended shape passes.
    #[test]
    fn covers_must_name_another_array_field_on_the_same_step() {
        let reg = StepRegistry::v1();
        let mk = |name: &str, field_type: &str, covers: Option<&str>| boss_core::job::StepField {
            required: true,
            covers: covers.map(str::to_string),
            ..boss_core::job::StepField::new(name, field_type)
        };
        let spec_with = |fields: Vec<boss_core::job::StepField>| {
            WorkflowSpec::platform_seed(
                "doc",
                "doc",
                "test",
                vec!["custom".into()],
                vec![
                    StepSpec {
                        title: "drafted".into(),
                        kind: "trigger".into(),
                        ready_when: "true".into(),
                        metadata_defaults: serde_json::json!({
                            "trigger_kind": "operator", "trigger_name": "t"
                        }),
                        ..Default::default()
                    },
                    StepSpec {
                        title: "review".into(),
                        kind: "task".into(),
                        ready_when: "steps.drafted.done".into(),
                        fields,
                        terminal: Some(Terminal {
                            outcome: "published".into(),
                        }),
                        ..Default::default()
                    },
                ],
            )
        };
        let covers_errs = |fields| {
            validate_workflow(&spec_with(fields), &reg)
                .into_iter()
                .filter(|e| e.reason.contains("covers"))
                .map(|e| e.reason)
                .collect::<Vec<_>>()
        };
        assert!(
            covers_errs(vec![
                mk("questions", "array", None),
                mk("resolutions", "array", Some("questions"))
            ])
            .is_empty(),
            "the intended shape passes"
        );
        let e = covers_errs(vec![mk("resolutions", "array", Some("questions"))]);
        assert!(
            e.iter().any(|r| r.contains("no field of that name")),
            "{e:?}"
        );
        let e = covers_errs(vec![
            mk("questions", "string", None),
            mk("resolutions", "array", Some("questions")),
        ]);
        assert!(e.iter().any(|r| r.contains("not an array")), "{e:?}");
        let e = covers_errs(vec![
            mk("questions", "array", None),
            mk("resolutions", "string", Some("questions")),
        ]);
        assert!(e.iter().any(|r| r.contains("not an array")), "{e:?}");
        let e = covers_errs(vec![mk("resolutions", "array", Some("resolutions"))]);
        assert!(e.iter().any(|r| r.contains("itself")), "{e:?}");

        // `binds` (design 26a89f11) is the same kind of relation — two
        // array fields on one step, related by element anchor — so it is
        // held to the same rule: a binds that names nothing, a
        // non-array, or itself would be stored and never checked.
        let bind = |name: &str, field_type: &str, binds: Option<&str>| boss_core::job::StepField {
            binds: binds.map(str::to_string),
            ..mk(name, field_type, None)
        };
        let binds_errs = |fields| {
            validate_workflow(&spec_with(fields), &reg)
                .into_iter()
                .filter(|e| e.reason.contains("binds"))
                .map(|e| e.reason)
                .collect::<Vec<_>>()
        };
        assert!(
            binds_errs(vec![
                bind("questions", "array", Some("exhibits")),
                bind("exhibits", "array", None),
            ])
            .is_empty(),
            "the intended shape passes"
        );
        let e = binds_errs(vec![bind("questions", "array", Some("exhibits"))]);
        assert!(
            e.iter().any(|r| r.contains("no field of that name")),
            "{e:?}"
        );
        let e = binds_errs(vec![
            bind("questions", "array", Some("exhibits")),
            bind("exhibits", "string", None),
        ]);
        assert!(e.iter().any(|r| r.contains("not an array")), "{e:?}");
        let e = binds_errs(vec![bind("questions", "array", Some("questions"))]);
        assert!(e.iter().any(|r| r.contains("itself")), "{e:?}");

        // A value bound describes array ELEMENTS, like item_keys, and on
        // any other field would never be checked.
        let bounded = |field_type: &str| boss_core::job::StepField {
            item_value_max_bytes: Some(262_144),
            ..mk("exhibits", field_type, None)
        };
        let bound_errs = |fields| {
            validate_workflow(&spec_with(fields), &reg)
                .into_iter()
                .filter(|e| e.reason.contains("item_value_max_bytes"))
                .map(|e| e.reason)
                .collect::<Vec<_>>()
        };
        assert!(bound_errs(vec![bounded("array")]).is_empty());
        assert_eq!(bound_errs(vec![bounded("string")]).len(), 1);

        // `item_one_of` (design 26a89f11's file_refs arm) describes array
        // elements too, and is held the way binds is: on a non-array it
        // would never be checked; with fewer than two keys it is not a
        // choice; a key also in item_keys would be required AND
        // exclusive at once; a repeated key is a choice between one
        // thing and itself.
        let one_of =
            |field_type: &str, keys: &[&str], item_keys: &[&str]| boss_core::job::StepField {
                item_one_of: keys.iter().map(|k| k.to_string()).collect(),
                item_keys: item_keys.iter().map(|k| k.to_string()).collect(),
                ..mk("exhibits", field_type, None)
            };
        let one_of_errs = |fields| {
            validate_workflow(&spec_with(fields), &reg)
                .into_iter()
                .filter(|e| e.reason.contains("item_one_of"))
                .map(|e| e.reason)
                .collect::<Vec<_>>()
        };
        assert!(
            one_of_errs(vec![one_of(
                "array",
                &["html", "file_ref"],
                &["anchor", "title"]
            )])
            .is_empty(),
            "the intended shape passes"
        );
        let e = one_of_errs(vec![one_of("string", &["html", "file_ref"], &[])]);
        assert!(e.iter().any(|r| r.contains("not an array")), "{e:?}");
        let e = one_of_errs(vec![one_of("array", &["html"], &[])]);
        assert!(e.iter().any(|r| r.contains("at least two")), "{e:?}");
        let e = one_of_errs(vec![one_of("array", &["html", "file_ref"], &["html"])]);
        assert!(
            e.iter()
                .any(|r| r.contains("item_keys") && r.contains("html")),
            "{e:?}"
        );
        let e = one_of_errs(vec![one_of("array", &["html", "html"], &[])]);
        assert!(e.iter().any(|r| r.contains("more than once")), "{e:?}");
    }

    /// An empty string can never be a member of an enum, so `""` as a
    /// metadata_default on an enum field is the unset placeholder the
    /// executor overwrites — the reading `""` already gets on date /
    /// date-time / uri. user-feedback's design-review step seeds
    /// `verdict = ""` so boss-expr has a key to read before the step
    /// completes; that default must not read as a type error once the
    /// kind bundle declares the verdict vocabulary. A NON-empty value
    /// outside the set is still a real default and still refused.
    #[test]
    fn an_empty_string_default_on_an_enum_field_is_a_placeholder() {
        let reg = StepRegistry::v1();
        let spec_with = |default: &str| {
            WorkflowSpec::platform_seed(
                "route",
                "route",
                "test",
                vec!["custom".into()],
                vec![
                    StepSpec {
                        title: "opened".into(),
                        kind: "trigger".into(),
                        ready_when: "true".into(),
                        metadata_defaults: serde_json::json!({
                            "trigger_kind": "operator", "trigger_name": "t"
                        }),
                        ..Default::default()
                    },
                    StepSpec {
                        title: "decide".into(),
                        kind: "task".into(),
                        ready_when: "steps.opened.done".into(),
                        fields: vec![boss_core::job::StepField {
                            required: true,
                            ..boss_core::job::StepField::new("route", "ship|scrap")
                        }],
                        metadata_defaults: serde_json::json!({ "route": default }),
                        terminal: Some(Terminal {
                            outcome: "decided".into(),
                        }),
                        ..Default::default()
                    },
                ],
            )
        };
        let errs = validate_workflow(&spec_with(""), &reg);
        assert!(
            !errs.iter().any(|e| e.reason.contains("`route`")),
            "an empty-string default on an enum field is the unset placeholder: {errs:?}"
        );
        let errs = validate_workflow(&spec_with("teleport"), &reg);
        assert!(
            errs.iter()
                .any(|e| e.step == "decide" && e.reason.contains("`route`")),
            "a non-empty default outside the set is still refused: {errs:?}"
        );
    }

    #[test]
    fn missing_trigger_fails() {
        let reg = StepRegistry::v1();
        let mut spec = viable_spec("no-trigger");
        spec.steps[0].ready_when = "steps.finish.done".into(); // no "true"
        let errs = validate_workflow(&spec, &reg);
        assert!(errs.iter().any(|e| e.reason.contains("no trigger")));
    }

    #[test]
    fn missing_terminal_fails() {
        let reg = StepRegistry::v1();
        let mut spec = viable_spec("no-terminal");
        spec.steps[1].terminal = None;
        let errs = validate_workflow(&spec, &reg);
        assert!(errs.iter().any(|e| e.reason.contains("no terminal")));
    }

    #[test]
    fn dangling_reference_fails() {
        let reg = StepRegistry::v1();
        let mut spec = viable_spec("dangling");
        spec.steps[1].ready_when = "steps.ghost.done".into();
        let errs = validate_workflow(&spec, &reg);
        assert!(
            errs.iter()
                .any(|e| e.reason.contains("unknown step `ghost`"))
        );
    }

    #[test]
    fn cycle_fails() {
        let reg = StepRegistry::v1();
        let mut spec = viable_spec("cyclic");
        // start depends on finish, finish depends on start.
        spec.steps[0].ready_when = "steps.finish.done".into();
        spec.steps[1].ready_when = "steps.start.done".into();
        let errs = validate_workflow(&spec, &reg);
        assert!(errs.iter().any(|e| e.reason.contains("cycle")));
    }

    #[test]
    fn unreachable_step_fails() {
        let reg = StepRegistry::v1();
        let mut spec = viable_spec("unreachable");
        // An island step depending on nothing reachable and reaching
        // no terminal.
        spec.steps.push(StepSpec {
            title: "island".into(),
            kind: "task".into(),
            ready_when: "steps.island.done".into(), // self-ref → its own cycle guard
            ..Default::default()
        });
        let errs = validate_workflow(&spec, &reg);
        assert!(!errs.is_empty());
    }

    #[test]
    fn fork_orphan_outcome_is_caught() {
        // approval.decision is an enum approved|rejected|changes-requested.
        // Cover only "approved" → the other two are orphan outcomes.
        let reg = StepRegistry::v1();
        let spec = WorkflowSpec::platform_seed(
            "fork",
            "fork",
            "test",
            vec!["asset".into()],
            vec![
                StepSpec {
                    title: "decide".into(),
                    kind: "sign-off".into(),
                    ready_when: "true".into(),
                    ..Default::default()
                },
                StepSpec {
                    title: "ship".into(),
                    kind: "task".into(),
                    ready_when: "steps.decide.metadata.decision = \"approved\"".into(),
                    terminal: Some(Terminal {
                        outcome: "shipped".into(),
                    }),
                    ..Default::default()
                },
                StepSpec {
                    title: "scrap".into(),
                    kind: "task".into(),
                    ready_when: "steps.decide.metadata.decision = \"rejected\"".into(),
                    terminal: Some(Terminal {
                        outcome: "scrapped".into(),
                    }),
                    ..Default::default()
                },
            ],
        );
        let errs = validate_workflow(&spec, &reg);
        assert!(
            errs.iter()
                .any(|e| e.reason.contains("orphan outcome")
                    && e.reason.contains("changes-requested")),
            "expected changes-requested orphan, got: {errs:?}"
        );
    }

    /// `decide` answers `admit` or `return`; `admit` leads to one successor.
    fn admitted_to(ready_when: &str, terminal: bool) -> Vec<WorkflowLintError> {
        let ended = |outcome: &str| {
            Some(Terminal {
                outcome: outcome.into(),
            })
        };
        let step = |title: &str, ready_when: &str| StepSpec {
            title: title.into(),
            kind: "task".into(),
            ready_when: ready_when.into(),
            ..Default::default()
        };
        let spec = WorkflowSpec::platform_seed(
            "dock",
            "dock",
            "test",
            vec!["asset".into()],
            vec![
                StepSpec {
                    fields: vec![boss_core::job::StepField {
                        required: true,
                        ..boss_core::job::StepField::new("disposition", "admit|return")
                    }],
                    ..step("decide", "true")
                },
                StepSpec {
                    terminal: terminal.then(|| ended("boarded")).flatten(),
                    ..step("boarded", ready_when)
                },
                StepSpec {
                    terminal: ended("refused"),
                    ..step("refused", "steps.decide.metadata.disposition = \"return\"")
                },
            ],
        );
        validate_workflow(&spec, &StepRegistry::v1())
            .into_iter()
            .filter(|e| e.reason.contains("orphan outcome"))
            .collect()
    }

    #[test]
    fn an_outcome_that_leads_to_a_terminal_waiting_for_a_mark_is_handled() {
        let admitted = "steps.decide.metadata.disposition = \"admit\"";
        let merged = format!("{admitted} AND job.metadata.merged = \"true\"");
        assert_eq!(admitted_to(&merged, true), vec![]);
        // Work that waits for a mark is not an end the packet reaches, and
        // no other fact of the job is a mark.
        assert_eq!(admitted_to(&merged, false).len(), 1);
        for fact in [
            "job.returned.outcome = \"green\"",
            "job.unheld",
            "NOT (job.metadata.merged = \"true\") AND job.metadata.merged = \"true\"",
        ] {
            let waits = format!("{admitted} AND {fact}");
            assert_eq!(admitted_to(&waits, true).len(), 1, "{fact}");
        }
        // The mark does not answer for the outcome itself.
        let other =
            "steps.decide.metadata.disposition = \"return\" AND job.metadata.merged = \"true\"";
        assert_eq!(admitted_to(other, true).len(), 1);
    }

    #[test]
    fn a_successor_reading_another_steps_default_is_not_an_orphan() {
        // The re-routing shape (user-feedback v10): a branch is reachable
        // from EITHER the triage fork or a later working step that
        // reaches the same conclusion with better information.
        //
        // The second clause reads `steps.investigate.metadata.route`,
        // and `investigate` declares that key in `metadata_defaults` —
        // so at materialization the step carries it and the predicate
        // evaluates. Synthesizing the fork payload WITHOUT defaults made
        // the whole OR error on a missing identifier (boss-expr is
        // strict), which reported every triage outcome as an orphan and
        // refused a workflow that routes correctly at run time.
        let reg = StepRegistry::v1();
        let spec = WorkflowSpec::platform_seed(
            "reroute",
            "reroute",
            "test",
            vec!["asset".into()],
            vec![
                StepSpec {
                    title: "decide".into(),
                    kind: "task".into(),
                    ready_when: "true".into(),
                    fields: vec![boss_core::job::StepField {
                        required: true,
                        ..boss_core::job::StepField::new("route", "ship|scrap|investigate")
                    }],
                    ..Default::default()
                },
                StepSpec {
                    title: "investigate".into(),
                    kind: "task".into(),
                    ready_when: "steps.decide.metadata.route = \"investigate\"".into(),
                    fields: vec![boss_core::job::StepField {
                        required: true,
                        ..boss_core::job::StepField::new("route", "ship|scrap")
                    }],
                    // Stamped at materialization, so the step carries the
                    // key from the moment it exists — which is why the
                    // predicates below evaluate rather than error.
                    metadata_defaults: serde_json::json!({ "route": "scrap" }),
                    ..Default::default()
                },
                StepSpec {
                    title: "ship".into(),
                    kind: "task".into(),
                    ready_when: "(steps.decide.metadata.route = \"ship\") \
                                 OR (steps.investigate.metadata.route = \"ship\")"
                        .into(),
                    terminal: Some(Terminal {
                        outcome: "shipped".into(),
                    }),
                    ..Default::default()
                },
                StepSpec {
                    title: "scrap".into(),
                    kind: "task".into(),
                    ready_when: "(steps.decide.metadata.route = \"scrap\") \
                                 OR (steps.investigate.metadata.route = \"scrap\")"
                        .into(),
                    terminal: Some(Terminal {
                        outcome: "scrapped".into(),
                    }),
                    ..Default::default()
                },
            ],
        );
        let errs = validate_workflow(&spec, &reg);
        assert!(
            !errs.iter().any(|e| e.reason.contains("orphan outcome")),
            "every decision outcome is handled; got: {errs:?}"
        );
    }

    #[test]
    fn a_clause_reading_an_unrun_steps_unset_field_does_not_count_as_coverage() {
        // The other side of the payload fix, and the reason it seeds
        // declared fields on DONE steps only.
        //
        // `ship` is reachable only via a clause reading `watch`'s
        // `flag`, and `watch` has neither run nor declared a default —
        // so at run time `steps.watch.metadata.flag` is ABSENT. Since
        // 7b756357 boss-expr resolves that to `Absent`, which compares
        // FALSE against a literal, so `= "go"` is false in both the lint
        // synth and the engine: `ship` never becomes ready and route
        // "ship" is a genuine orphan. (A `!=` clause would read TRUE
        // over the same absent field — reachable, correctly not an
        // orphan — which is the semantics change; this test keeps the
        // `=` case, the one that stays unreachable, so it still proves
        // the lint is never more permissive than the engine.)
        let reg = StepRegistry::v1();
        let spec = WorkflowSpec::platform_seed(
            "unrun",
            "unrun",
            "test",
            vec!["asset".into()],
            vec![
                StepSpec {
                    title: "decide".into(),
                    kind: "task".into(),
                    ready_when: "true".into(),
                    fields: vec![boss_core::job::StepField {
                        required: true,
                        ..boss_core::job::StepField::new("route", "ship|scrap")
                    }],
                    ..Default::default()
                },
                StepSpec {
                    title: "watch".into(),
                    kind: "task".into(),
                    ready_when: "true".into(),
                    fields: vec![boss_core::job::StepField::new("flag", "string")],
                    ..Default::default()
                },
                StepSpec {
                    title: "ship".into(),
                    kind: "task".into(),
                    ready_when: "steps.decide.done AND steps.watch.metadata.flag = \"go\"".into(),
                    terminal: Some(Terminal {
                        outcome: "shipped".into(),
                    }),
                    ..Default::default()
                },
                StepSpec {
                    title: "scrap".into(),
                    kind: "task".into(),
                    ready_when: "steps.decide.metadata.route = \"scrap\"".into(),
                    terminal: Some(Terminal {
                        outcome: "scrapped".into(),
                    }),
                    ..Default::default()
                },
            ],
        );
        let errs = validate_workflow(&spec, &reg);
        assert!(
            errs.iter()
                .any(|e| e.reason.contains("orphan outcome") && e.reason.contains("\"ship\"")),
            "route=\"ship\" is reachable only through a key that will not exist; \
             expected an orphan, got: {errs:?}"
        );
    }

    #[test]
    fn inline_field_enum_makes_fork_coverage_pass_without_a_fallback() {
        // A fork step whose kind declares no `outcome` enum (so the domain
        // is free-text by default) but which authors `outcome` inline as
        // `package|skip`. Both values are covered by a successor → the fork
        // is exhaustively covered and needs no `.done` fallback. This is how
        // a tenant seed (e.g. the brewery's packaging allocation) declares a
        // fork's vocabulary as data without a brewery-specific core StepType.
        let reg = StepRegistry::v1();
        let spec = WorkflowSpec::platform_seed(
            "inline-fork",
            "inline-fork",
            "test",
            vec!["asset".into()],
            vec![
                StepSpec {
                    title: "allocate".into(),
                    kind: "task".into(),
                    ready_when: "true".into(),
                    fields: vec![boss_core::job::StepField::new("outcome", "package|skip")],
                    ..Default::default()
                },
                StepSpec {
                    title: "package".into(),
                    kind: "task".into(),
                    ready_when: "steps.allocate.metadata.outcome = \"package\"".into(),
                    terminal: Some(Terminal {
                        outcome: "packaged".into(),
                    }),
                    ..Default::default()
                },
                StepSpec {
                    title: "skip".into(),
                    kind: "task".into(),
                    ready_when: "steps.allocate.metadata.outcome = \"skip\"".into(),
                    terminal: Some(Terminal {
                        outcome: "skipped".into(),
                    }),
                    ..Default::default()
                },
            ],
        );
        let errs = validate_workflow(&spec, &reg);
        assert!(
            !errs.iter().any(|e| e.reason.contains("fork")),
            "inline package|skip enum should make the fork exhaustive, got: {errs:?}"
        );
    }

    #[test]
    fn inline_field_enum_still_catches_an_orphan_outcome() {
        // Same inline `outcome = package|skip`, but only "package" is handled.
        // "skip" is now a provable orphan (not free-text), so the lint must
        // flag it rather than silently accept an uncovered branch.
        let reg = StepRegistry::v1();
        let spec = WorkflowSpec::platform_seed(
            "inline-orphan",
            "inline-orphan",
            "test",
            vec!["asset".into()],
            vec![
                StepSpec {
                    title: "allocate".into(),
                    kind: "task".into(),
                    ready_when: "true".into(),
                    fields: vec![boss_core::job::StepField::new("outcome", "package|skip")],
                    ..Default::default()
                },
                StepSpec {
                    title: "package".into(),
                    kind: "task".into(),
                    ready_when: "steps.allocate.metadata.outcome = \"package\"".into(),
                    terminal: Some(Terminal {
                        outcome: "packaged".into(),
                    }),
                    ..Default::default()
                },
                StepSpec {
                    title: "hold".into(),
                    kind: "task".into(),
                    ready_when: "steps.allocate.metadata.outcome = \"package\"".into(),
                    terminal: Some(Terminal {
                        outcome: "held".into(),
                    }),
                    ..Default::default()
                },
            ],
        );
        let errs = validate_workflow(&spec, &reg);
        assert!(
            errs.iter()
                .any(|e| e.reason.contains("orphan outcome") && e.reason.contains("skip")),
            "expected `skip` orphan from the inline enum, got: {errs:?}"
        );
    }

    #[test]
    fn outreach_channel_outside_enum_fails_at_load_time() {
        let reg = StepRegistry::v1();
        let mut spec = viable_spec("regression-21");
        spec.steps[1].kind = "outreach".into();
        spec.steps[1].metadata_defaults =
            json!({ "channel": "in-person", "recipient_id": "{subject.id}" });
        let errs = validate_workflow(&spec, &reg);
        assert!(
            errs.iter()
                .any(|e| e.reason.contains("channel") && e.reason.contains("in-person")),
            "expected channel enum violation, got: {errs:?}"
        );
    }

    #[test]
    fn templated_subject_id_passes_string_field() {
        let reg = StepRegistry::v1();
        let mut spec = viable_spec("campaign");
        spec.steps[1].kind = "outreach".into();
        spec.steps[1].metadata_defaults =
            json!({ "channel": "email", "recipient_id": "{subject.id}" });
        // No Phase-0 violation (other phases still pass for this shape).
        assert!(
            !validate_workflow(&spec, &reg)
                .iter()
                .any(|e| e.reason.contains("metadata_defaults")),
            "{{subject.id}} is a valid string template"
        );
    }

    // ----- Phase 4: a sign-off cannot arrive blind -----

    /// Trigger -> work -> sign-off -> terminal. The sign-off depends on
    /// `work`, so `work` is where the constraint belongs.
    fn signoff_spec(kind: &str) -> WorkflowSpec {
        // category MUST be "platform" — Phase 4 is scoped to the
        // workflows this deployment operates, so a "test"-category
        // fixture would silently skip the very check under test.
        WorkflowSpec::platform_seed(
            kind,
            kind,
            "platform",
            vec!["asset".into()],
            vec![
                StepSpec {
                    title: "start".into(),
                    kind: "trigger".into(),
                    ready_when: "true".into(),
                    ..Default::default()
                },
                StepSpec {
                    title: "work".into(),
                    kind: "task".into(),
                    ready_when: "steps.start.done".into(),
                    ..Default::default()
                },
                StepSpec {
                    title: "approve".into(),
                    kind: "sign-off".into(),
                    ready_when: "steps.work.done".into(),
                    ..Default::default()
                },
                StepSpec {
                    title: "done".into(),
                    kind: "task".into(),
                    ready_when: "steps.approve.done".into(),
                    terminal: Some(Terminal {
                        outcome: "done".into(),
                    }),
                    ..Default::default()
                },
            ],
        )
    }

    fn required(name: &str) -> boss_core::job::StepField {
        boss_core::job::StepField {
            required: true,
            ..boss_core::job::StepField::new(name, "string")
        }
    }

    #[test]
    fn station_return_contract_allows_legacy_rows_and_declared_outcomes() {
        let reg = StepRegistry::v1();
        let mut spec = viable_spec("station-return");
        let baseline = validate_workflow(&spec, &reg);
        assert!(baseline.is_empty(), "{baseline:?}");
        spec.metadata["returns"] = json!({
            "version": 1, "outcomes": [{"outcome": "done", "required_fields": []}]
        });
        assert_eq!(validate_workflow(&spec, &reg), baseline);
    }

    #[test]
    fn station_return_contract_names_the_terminal_with_an_undeclared_outcome() {
        let reg = StepRegistry::v1();
        let mut spec = viable_spec("station-return");
        spec.metadata["returns"] = json!({
            "version": 1, "outcomes": [{"outcome": "refused", "required_fields": []}]
        });
        assert!(
            validate_workflow(&spec, &reg)
                .iter()
                .any(|e| e.step == "finish"
                    && e.reason.contains("done")
                    && e.reason.contains("returns"))
        );
    }

    #[test]
    fn station_return_contract_does_not_credit_step_metadata_as_packet_output() {
        let reg = StepRegistry::v1();
        let mut spec = viable_spec("station-return");
        spec.steps[1].fields.push(required("result"));
        spec.metadata["returns"] = json!({
            "version": 1, "outcomes": [{"outcome": "done", "required_fields": ["result"]}]
        });
        assert!(
            validate_workflow(&spec, &reg)
                .iter()
                .any(|e| e.step == "finish"
                    && e.reason.contains("result")
                    && e.reason.contains("packet"))
        );
    }

    /// start → measure → finish, `done` requiring `return_output.verdict`,
    /// which `metadata.packet_outputs` copies from `producer`'s required
    /// `verdict`. `finish` becomes ready on `finish_ready_when`.
    fn station_returning(producer: &str, finish_ready_when: &str) -> WorkflowSpec {
        let mut spec = viable_spec("station-return");
        spec.steps.insert(
            1,
            StepSpec {
                title: "measure".into(),
                kind: "task".into(),
                ready_when: "steps.start.done".into(),
                ..Default::default()
            },
        );
        for step in &mut spec.steps[1..] {
            step.fields.push(required("verdict"));
        }
        spec.steps[2].ready_when = finish_ready_when.into();
        spec.metadata["returns"] = json!({
            "version": 1,
            "outcomes": [{"outcome": "done", "required_fields": ["return_output.verdict"]}]
        });
        spec.metadata["packet_outputs"] = json!([
            {"step": producer, "field": "verdict", "packet_field": "return_output.verdict"}
        ]);
        spec
    }

    fn uncredited(spec: &WorkflowSpec) -> bool {
        validate_workflow(spec, &StepRegistry::v1())
            .iter()
            .any(|e| {
                e.step == "finish"
                    && e.reason.contains("return_output.verdict")
                    && e.reason.contains("without a guaranteed packet output")
            })
    }

    /// THE GUARANTEE (dbcc0fed, design ac03ddee D9(b)): a contract field
    /// is credited at publish when a declared packet output copies it
    /// from a required field of a step the terminal cannot be reached
    /// without COMPLETING — the terminal itself, or a step its
    /// `ready_when` requires `done` (which reads completed, never
    /// skipped), closed over those steps' own requirements.
    #[test]
    fn station_return_contract_credits_an_output_its_terminal_cannot_skip() {
        let terminal = station_returning("finish", "steps.measure.done");
        let errors = validate_workflow(&terminal, &StepRegistry::v1());
        assert!(errors.is_empty(), "{errors:?}");
        assert!(!uncredited(&station_returning(
            "measure",
            "steps.measure.done"
        )));
        assert!(!uncredited(&station_returning(
            "measure",
            "(steps.start.done AND steps.measure.done)"
        )));
        // `finish` needs measure done, and measure needed start done.
        let mut upstream = station_returning("start", "steps.measure.done");
        upstream.steps[0].fields.push(required("verdict"));
        assert!(!uncredited(&upstream));
    }

    #[test]
    fn station_return_contract_credits_only_evidence_written_by_a_handoff() {
        let registry = StepRegistry::v1();
        let mut spec = station_returning("measure", "steps.measure.done");
        spec.steps[1].kind = crate::station_frames::AT_STATION.into();
        spec.steps[1].metadata_defaults = json!({"station": "child"});
        assert!(
            uncredited(&spec),
            "a hand-off's completion must not credit an authored field"
        );

        for (field, field_type) in [
            ("returned", "string"),
            ("frame_id", "non-empty-string"),
            ("returned_at", "date-time"),
        ] {
            spec.steps[1].fields[0] = boss_core::job::StepField {
                required: true,
                ..boss_core::job::StepField::new(field, field_type)
            };
            spec.metadata["packet_outputs"][0]["field"] = json!(field);
            let errors = validate_workflow(&spec, &registry);
            assert!(errors.is_empty(), "{errors:?}");
        }

        spec.steps[1].fields[0].field_type = "boolean".into();
        assert!(uncredited(&spec));
    }

    /// A producer the terminal can be reached without is not a
    /// guarantee: an alternative branch, an optional field, or a
    /// declaration the writer would refuse each leave the field named.
    #[test]
    fn station_return_contract_names_a_field_a_reachable_path_leaves_empty() {
        assert!(uncredited(&station_returning(
            "measure",
            "steps.start.done OR steps.measure.done"
        )));
        assert!(uncredited(&station_returning(
            "measure",
            "steps.start.done"
        )));
        assert!(uncredited(&station_returning(
            "measure",
            "steps.measure.metadata.verdict != \"\""
        )));
        let mut optional = station_returning("measure", "steps.measure.done");
        optional.steps[1].fields[0].required = false;
        assert!(uncredited(&optional));
        let mut missing = station_returning("nowhere", "steps.measure.done");
        assert!(uncredited(&missing));
        missing.metadata["packet_outputs"] = json!([{"step": "measure"}]);
        assert!(
            validate_workflow(&missing, &StepRegistry::v1())
                .iter()
                .any(|e| e.step.is_empty() && e.reason.contains("metadata.packet_outputs"))
        );
    }

    #[test]
    fn station_return_contract_refuses_malformed_metadata() {
        let reg = StepRegistry::v1();
        let mut spec = viable_spec("station-return");
        for invalid in [
            Value::Null,
            json!({"version": 0, "outcomes": [{"outcome": "completed"}]}),
            json!({"version": 1, "outcomes": []}),
            json!({"version": 1, "outcomes": [{"outcome": "completed"}, {"outcome": "completed"}]}),
            json!({"version": 1, "outcomes": [{"outcome": "completed", "required_fields": ["result", "result"]}]}),
            json!({"version": 1, "outcomes": [{"outcome": "completed", "required_fields": ["scratch.result"]}]}),
            json!({"version": 1, "outcomes": [{"outcome": "completed", "fields": ["result"]}]}),
        ] {
            spec.metadata["returns"] = invalid;
            assert!(
                validate_workflow(&spec, &reg)
                    .iter()
                    .any(|e| e.step.is_empty() && e.reason.contains("metadata.returns")),
                "accepted {}",
                spec.metadata["returns"],
            );
        }
    }

    /// THE DEFECT: a sign-off reachable with nothing on it. Shipped to
    /// David three times before this lint existed.
    #[test]
    fn a_sign_off_with_no_guaranteed_context_fails() {
        let reg = StepRegistry::v1();
        let errs = validate_workflow(&signoff_spec("blind"), &reg);
        let hit = errs.iter().find(|e| e.step == "approve");
        let hit = hit.expect("a blind sign-off must be refused");
        assert!(hit.reason.contains("no context"), "{}", hit.reason);
        // The refusal must name what to fix and where.
        assert!(hit.reason.contains("predecessor"), "{}", hit.reason);
        assert!(
            hit.reason.contains("work"),
            "must name the dependency: {}",
            hit.reason
        );
    }

    /// THE FIX DAVID SPECIFIED: the constraint on the step BEFORE.
    #[test]
    fn a_required_field_on_the_predecessor_satisfies_it() {
        let reg = StepRegistry::v1();
        let mut spec = signoff_spec("guarded");
        spec.steps[1].fields.push(required("sign_off_context"));
        // Phase 5 still (correctly) wants a record on the step itself,
        // so filter to THIS phase's concern rather than any error on
        // the step.
        assert!(
            validate_workflow(&spec, &reg)
                .iter()
                .all(|e| e.step != "approve" || !e.reason.contains("no context")),
            "a required field on the dependency guarantees the context exists"
        );
    }

    /// An OPTIONAL field on the predecessor does NOT satisfy it — it can
    /// complete without ever being filled, which is the whole failure.
    #[test]
    fn an_optional_field_on_the_predecessor_does_not_satisfy_it() {
        let reg = StepRegistry::v1();
        let mut spec = signoff_spec("optional");
        spec.steps[1]
            .fields
            .push(boss_core::job::StepField::new("sign_off_context", "string"));
        assert!(
            validate_workflow(&spec, &reg)
                .iter()
                .any(|e| e.step == "approve"),
            "optional means it can arrive empty, which is the defect"
        );
    }

    /// A step that carries its own procedure or its own required field
    /// is fine too — the rule asks that context be GUARANTEED, not that
    /// it arrive from any particular direction.
    #[test]
    fn a_sign_off_carrying_its_own_context_passes() {
        let reg = StepRegistry::v1();
        let mut own_proc = signoff_spec("own-proc");
        own_proc.steps[2].metadata_defaults = json!({"procedure": "what to check"});
        // A procedure satisfies Phase 4 (context) but not Phase 5 (a
        // record) — filter to this phase's reason.
        assert!(
            validate_workflow(&own_proc, &reg)
                .iter()
                .all(|e| e.step != "approve" || !e.reason.contains("no context"))
        );

        let mut own_field = signoff_spec("own-field");
        own_field.steps[2].fields.push(required("decision"));
        assert!(
            validate_workflow(&own_field, &reg)
                .iter()
                .all(|e| e.step != "approve")
        );
    }

    // ----- Phase 5: a decision must leave a record -----

    /// THE DEFECT (cdfe2e1a): 62 of 100 completed sign-offs recorded
    /// nothing, because nothing required anything at completion.
    #[test]
    fn a_decision_that_can_complete_empty_fails() {
        let reg = StepRegistry::v1();
        let errs = validate_workflow(&signoff_spec("empty-ok"), &reg);
        let hit = errs
            .iter()
            .find(|e| e.step == "approve" && e.reason.contains("complete EMPTY"))
            .expect("a recordless decision point must be refused");
        // The refusal must name the remedy the corpus settled on.
        assert!(hit.reason.contains("`decision`"), "{}", hit.reason);
    }

    /// A required field on the step itself is the fix — completion
    /// validates required metadata, so the record cannot be lost.
    #[test]
    fn a_decision_with_its_own_required_field_passes_phase_five() {
        let reg = StepRegistry::v1();
        let mut spec = signoff_spec("records");
        spec.steps[2].fields.push(required("decision"));
        assert!(
            validate_workflow(&spec, &reg)
                .iter()
                .all(|e| !e.reason.contains("complete EMPTY")),
        );
    }

    /// THE DISTINGUISHING CASE: a predecessor requirement satisfies
    /// Phase 4 and does nothing for Phase 5 — the packet still reaches
    /// the approver with context and leaves with no judgement recorded.
    /// This is precisely how 4e0e42b2 arrived full and 188d79ea left
    /// empty on the same day.
    #[test]
    fn a_predecessor_requirement_does_not_make_a_decision_recorded() {
        let reg = StepRegistry::v1();
        let mut spec = signoff_spec("dep-only");
        spec.steps[1].fields.push(required("sign_off_context"));
        assert!(
            validate_workflow(&spec, &reg)
                .iter()
                .any(|e| e.step == "approve" && e.reason.contains("complete EMPTY")),
            "context arriving is not the same as a record leaving"
        );
    }

    /// Unscoped to category, unlike Phase 4: a tenant CFO's empty
    /// sign-off loses a judgement exactly as a platform one does, and
    /// the remedy needs no domain knowledge.
    #[test]
    fn phase_five_judges_tenant_workflows_too() {
        let reg = StepRegistry::v1();
        let mut spec = signoff_spec("tenant");
        spec.category = "operations".into();
        assert!(
            validate_workflow(&spec, &reg)
                .iter()
                .any(|e| e.step == "approve" && e.reason.contains("complete EMPTY")),
        );
    }

    /// Scoped to sign-offs on purpose: 69 agent-facing steps were still
    /// arriving blind when this shipped, and failing those here would
    /// quarantine most of the system at boot.
    #[test]
    fn a_blind_task_step_is_not_failed_by_this_phase() {
        let reg = StepRegistry::v1();
        let mut spec = signoff_spec("task-blind");
        spec.steps[2].kind = "task".into();
        assert!(
            validate_workflow(&spec, &reg)
                .iter()
                .all(|e| e.step != "approve"),
            "this phase judges human decision points only"
        );
    }

    // -----------------------------------------------------------------
    // Phase 6 — a job-metadata-gated terminal must not fire on create.
    // -----------------------------------------------------------------

    /// A retrospective/incident shape: a trigger, an analysis step, a
    /// happy terminal, and a `superseded` terminal gated on a
    /// job-metadata marker. The marker's whole job is to HOLD the
    /// terminal until a person sets it.
    fn incident_shape(superseded_ready_when: &str) -> WorkflowSpec {
        WorkflowSpec::platform_seed(
            "incident-post-mortem",
            "Incident post-mortem",
            "test",
            vec!["custom".into()],
            vec![
                StepSpec {
                    title: "recorded".into(),
                    kind: "trigger".into(),
                    ready_when: "true".into(),
                    metadata_defaults: json!({
                        "trigger_kind": "operator", "trigger_name": "incident-recorded"
                    }),
                    ..Default::default()
                },
                StepSpec {
                    title: "analysis".into(),
                    kind: "task".into(),
                    ready_when: "steps.recorded.done".into(),
                    ..Default::default()
                },
                StepSpec {
                    title: "complete".into(),
                    kind: "outcome".into(),
                    ready_when: "steps.analysis.done".into(),
                    metadata_defaults: json!({ "outcome_kind": "completed" }),
                    terminal: Some(Terminal {
                        outcome: "completed".into(),
                    }),
                    ..Default::default()
                },
                StepSpec {
                    title: "superseded".into(),
                    kind: "outcome".into(),
                    ready_when: superseded_ready_when.into(),
                    metadata_defaults: json!({ "outcome_kind": "aborted" }),
                    terminal: Some(Terminal {
                        outcome: "superseded".into(),
                    }),
                    ..Default::default()
                },
            ],
        )
    }

    /// THE BUG (backlog-item cb9661fe, reproduced live 2026-09-07).
    /// `job.metadata.superseded_by != ""` over an ABSENT field is TRUE:
    /// a missing path resolves to `Absent`, which is unequal to every
    /// literal (boss-expr, design 7b756357). The trigger auto-completes
    /// at materialization, so the terminal is ready the instant the Job
    /// opens, and the dispatcher's complete-on-ready rule closes it as
    /// `superseded` before any step can be filled. The marker gate is a
    /// no-op — exactly the shape the `abandoned`/`cancelled` terminals
    /// were hand-fixed against, now caught for every workflow.
    #[test]
    fn a_metadata_marker_terminal_that_fires_when_the_marker_is_absent_is_refused() {
        let reg = StepRegistry::v1();
        let spec = incident_shape("steps.recorded.done AND job.metadata.superseded_by != \"\"");
        let errs = validate_workflow(&spec, &reg);
        assert!(
            errs.iter()
                .any(|e| e.step == "superseded" && e.reason.contains("freshly-created Job")),
            "a terminal that fires while its metadata marker is absent must be refused: {errs:?}"
        );
    }

    /// A bare `NOT job.metadata.<flag>` over an absent flag is TRUE in
    /// boolean position — the same footgun in its negated form, and it
    /// closes the Job on create just as surely.
    #[test]
    fn a_bare_not_metadata_terminal_is_refused() {
        let reg = StepRegistry::v1();
        let spec = incident_shape("steps.recorded.done AND NOT job.metadata.superseded_by");
        let errs = validate_workflow(&spec, &reg);
        assert!(
            errs.iter()
                .any(|e| e.step == "superseded" && e.reason.contains("freshly-created Job")),
            "a `NOT job.metadata.x` terminal fires on create over an absent flag: {errs:?}"
        );
    }

    /// THE FIX. `field > ""` is the boss-expr idiom for "present and a
    /// non-empty string": an absent path orders against nothing (false),
    /// `"" > ""` is false, and any non-empty string is greater. So the
    /// marker gate now HOLDS until a person sets `superseded_by`, and
    /// the workflow is otherwise viable.
    #[test]
    fn the_present_and_nonempty_idiom_holds_the_terminal() {
        let reg = StepRegistry::v1();
        let spec = incident_shape("steps.recorded.done AND job.metadata.superseded_by > \"\"");
        let errs = validate_workflow(&spec, &reg);
        assert!(
            errs.is_empty(),
            "`superseded_by > \"\"` holds until the marker is set — no finding: {errs:?}"
        );
    }

    /// The `= "true"` marker idiom (used by every `abandoned` terminal)
    /// already holds correctly: `Absent = "true"` is false, so the
    /// terminal waits. Phase 6 must not flag it.
    #[test]
    fn an_equality_marker_terminal_is_not_flagged() {
        let reg = StepRegistry::v1();
        let spec = incident_shape("steps.recorded.done AND job.metadata.superseded_by = \"true\"");
        assert!(
            validate_workflow(&spec, &reg)
                .iter()
                .all(|e| e.step != "superseded"),
            "an `= \"value\"` marker gate holds when the marker is absent"
        );
    }

    /// A terminal gated only on step completions (no job-metadata
    /// marker) is out of scope: the minimal viable workflow's terminal
    /// fires off the trigger by design, and a `result != "ok"` failure
    /// branch reads a step's OWN required-at-done metadata. Phase 6 keys
    /// on a job-metadata reference so it touches neither.
    #[test]
    fn a_step_gated_terminal_is_not_flagged() {
        let reg = StepRegistry::v1();
        let spec = incident_shape("steps.analysis.done");
        assert!(
            validate_workflow(&spec, &reg)
                .iter()
                .all(|e| e.step != "superseded"),
            "a terminal with no job-metadata marker is out of Phase 6's scope"
        );
    }
}
