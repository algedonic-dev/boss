//! `boss triage` / `boss fold` / `boss hold` / `boss release` — the
//! step writes an operator kept hand-building, with the body READ off
//! the step's own declared fields instead of typed from memory.
//!
//! WHY. Retro 27fad542 counted ten hand-built `boss-api PUT
//! /api/jobs/{id}/steps/{sid}` calls in two days (window
//! 2026-09-16T23:55Z to 09-18T14:00Z): three triage dispositions on
//! backlog-items, three design-doc fold steps, one decision packet's
//! build step, and three or four review-step holds and releases on
//! parked cars (backlog 0d2e1655). Every one carried a body typed from
//! memory of the step's field names — `disposition`, `evidence`,
//! `fold_change`, `hold` — the retro's own class B, a value typed
//! instead of read. A field name typed wrong does not error: the API
//! merges the body over the step and stores an unknown key as an
//! annotation, while the required one stays missing until
//! required-at-done refuses it — or, on a step with nothing required,
//! never. `boss job file` and `boss gate` retired the same class of
//! curl for filing; these retire it for completing.
//!
//! THE BODY IS READ, NOT TYPED. A materialised step carries the
//! `fields` its Workflow row declared, at the version the packet is
//! pinned to — the very list `update_step` validates a completion
//! against (`validate_authored_fields(&step.fields, ..)`). Each verb
//! reads that list off the packet and refuses what the row does not
//! declare: a disposition outside the enum is refused NAMING the enum;
//! `--evidence` lands in whichever text field the row declares
//! (`evidence` on a backlog-item, `finding` on user-feedback) and is
//! refused when the row declares neither; a fold on a doc whose review
//! is not done is refused naming the anchors still open. The one key
//! no row declares is `hold`: it is a MARKER, read by
//! `boss_jobs::stranded::marked` on the car's review step, and
//! written here in exactly that shape — a non-blank string to hold,
//! the key removed to release.
//!
//! CONFIRMATION OVER STATUS CODES, as `boss job patch` does. Every
//! write reads the packet back and fails unless the step holds what
//! was sent, then prints where the packet stands NOW — the next open
//! step and who holds it — because that is the question the operator
//! asked next, by hand, every time.
//!
//! Signed as the actor running the verb (`identity`), never the
//! conductor (5083d6f5): an unnamed write is refused before it goes.

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value, json};

use crate::identity;
use crate::review_verdict::Releaser;

/// `boss retire` — an item past triage onto its withdrawal terminal
/// (backlog 7506fced). A child module, so it writes through this
/// module's `Wire` doors rather than a copy of them.
mod retire;

/// `boss step ask-human` — a READY step put in front of a person at
/// runtime, with the ask their own queue reads (backlog bf04cfca). A
/// child module for the same reason as `retire`.
mod ask_human;

/// Top-level registration — see `merged::Cmd` for why the variants
/// live in their verb's module (84f9fbc0).
#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Complete a packet's ready `triage` step, in the shape its Workflow row declares.
    ///
    /// The disposition must be one of the values the step's
    /// `disposition` field enumerates (the refusal names them), the
    /// evidence lands in the text field the row declares, and
    /// `duplicate` records `--of` as `duplicate_of`. Reads the packet
    /// back and prints the step it stands at now.
    Triage {
        /// The backlog-item or user-feedback: 8+ characters of its id, or the full uuid.
        item: String,
        /// The route: one of the values the step's `disposition` field declares.
        disposition: String,
        /// What was measured. Written to the text field the row declares
        /// (`evidence` on a backlog-item, `finding` on user-feedback).
        /// SINGLE-quote it: inside double quotes a backticked word is
        /// run by the shell and lands as a hole (backlog 2376b89e).
        #[arg(long, required_unless_present = "evidence_file")]
        evidence: Option<String>,
        /// The evidence, read from this file — no shell between the
        /// bytes and the record. Exclusive with --evidence.
        #[arg(long, conflicts_with = "evidence")]
        evidence_file: Option<std::path::PathBuf>,
        /// With `duplicate`: the packet this one duplicates (8+ characters
        /// of its id, or the full uuid). Recorded as `duplicate_of`.
        #[arg(long)]
        of: Option<String>,
        /// Classify a backlog item under a registered company outcome slug or
        /// `upkeep`. Omit to retain the existing classification. An untagged
        /// item reads as upkeep.
        #[arg(long, value_name = "SLUG")]
        company_outcome: Option<String>,
        /// Mark the item trust-boundary: its car waits at the dock HELD
        /// for an adversarial review. One of the areas
        /// `infra/platform/trust-areas.toml` lists (a name it does not
        /// list is refused, naming them). Written onto the packet as
        /// `metadata.trust_boundary`, which `boss brief`/`boss dispatch`
        /// print with the `--hold` the builder's gate needs, and which
        /// `boss gate` refuses a park without `--hold` on (backlog
        /// 486dde37). A `build` or `design` route without it names the
        /// areas. The list is read from the worktree the verb runs in,
        /// else the tree `BOSS_TREE` names (the published door sets it
        /// to its own generation; without isolation, the pod's shim),
        /// else the one this binary was built from; with none of them it
        /// refuses before writing, naming each (backlog a693cf9d).
        #[arg(long, value_name = "AREA", requires = "trust_reason")]
        trust_boundary: Option<String>,
        /// What crosses the area — recorded beside it for the builder
        /// and the reviewer. SINGLE-quote it (backlog 2376b89e).
        #[arg(long, value_name = "WHY", requires = "trust_boundary")]
        trust_reason: Option<String>,
    },
    /// Mark an item trust-boundary after its triage: its car waits at the dock HELD.
    ///
    /// The door for an item triaged before the mark existed, or whose
    /// triager missed it (backlog b9352041). The area must be one
    /// `infra/platform/trust-areas.toml` lists — the refusal names them —
    /// and the mark is written as `metadata.trust_boundary` through the
    /// job's merge door, then read back. It touches no step. An item
    /// already marked in that area is left as it is and said so.
    Mark {
        /// The item: 8+ characters of its id, or the full uuid.
        item: String,
        /// The area the change crosses — one the list holds.
        #[arg(long, value_name = "AREA")]
        trust_boundary: String,
        /// What crosses the area — recorded beside it for the builder
        /// and the reviewer. SINGLE-quote it (backlog 2376b89e).
        #[arg(
            long,
            value_name = "WHY",
            required_unless_present = "trust_reason_file"
        )]
        trust_reason: Option<String>,
        /// The reason, read from this file — no shell between the bytes
        /// and the record. Exclusive with --trust-reason.
        #[arg(long, conflicts_with = "trust_reason")]
        trust_reason_file: Option<std::path::PathBuf>,
    },
    /// Complete a design-doc's ready `fold` step with what current truth gained.
    ///
    /// Refuses while the review is not done, naming the anchors still
    /// open. Prints the terminal the doc reached.
    Fold {
        /// The design-doc: 8+ characters of its id, or the full uuid.
        design: String,
        /// What current truth gains from this doc, and where — the row's
        /// `fold_change`. SINGLE-quote it: inside double quotes a
        /// backticked word is run by the shell and lands as a hole
        /// (backlog 2376b89e).
        #[arg(long, required_unless_present = "change_file")]
        change: Option<String>,
        /// The change, read from this file — no shell between the bytes
        /// and the record. Exclusive with --change.
        #[arg(long, conflicts_with = "change")]
        change_file: Option<std::path::PathBuf>,
        /// WHERE the settled material landed — the file and section, or
        /// the car that carried it. Write `none` when the fold changed
        /// nothing. Required only when the row declares `folded_into`
        /// (design-doc from the version that added it; an in-flight
        /// packet pinned to an earlier one does not take it).
        /// SINGLE-quote it, like --change.
        #[arg(long)]
        folded_into: Option<String>,
    },
    /// Hold a parked car at the dock: it stays gated green and does not board.
    ///
    /// The hold is `metadata.hold` on the car's review step — the marker
    /// the conductor, the loading-dock row and `boss orient` all read.
    Hold {
        /// The car: its branch, or 8+ characters of its id.
        car: String,
        /// Why it must not ride yet. Recorded verbatim; the yard shows it.
        #[arg(long)]
        reason: String,
        /// Put a car-level stop on a car that has already recorded its
        /// separate Release. The Release stays on the record.
        #[arg(long, conflicts_with = "releaser")]
        car_stop: bool,
        /// Reserve the car's release for this actor (e.g. emp-david):
        /// written as `releaser` on the review step, where the release
        /// door's judge reads it. The release rule — which lifts a review
        /// hold on its dispatched reviewer's RELEASE verdict — is then
        /// refused, and the car waits for a person, as every held car did
        /// before the rule (design 393bdef6 Q1, backlog 0cfc57e6). A
        /// person's release is not refused by it.
        #[arg(long)]
        releaser: Option<String>,
    },
    /// Release a held car: the hold comes off its review step and it boards at the next tick.
    ///
    /// With `--diagnosis-file`, release a car the conductor holds after
    /// red trains instead: the diagnosis must name, by full id, the
    /// gate-run of a failed train the car rode (RED gate, or checked
    /// GREEN gate with completed failing Forge CI); `red_trains` is cleared and the look
    /// is appended to the car's `strike_releases` (backlog c96aac11). A
    /// one-car train that carried the car's own gate-run by reuse is named
    /// beside that gate-run (backlog cb2268d3).
    Release {
        /// The car: its branch, or 8+ characters of its id.
        car: String,
        /// Lift the car-level stop through its judged door. The existing
        /// Release and any hold on its step are left in place.
        #[arg(long, conflicts_with_all = ["diagnosis_file", "review"], requires = "stop_reason")]
        car_stop: bool,
        /// Reason recorded when lifting a car-level stop.
        #[arg(long, requires = "car_stop", group = "stop_reason")]
        reason: Option<String>,
        /// Read the lift reason from this file. Exclusive with --reason.
        #[arg(
            long,
            requires = "car_stop",
            conflicts_with = "reason",
            group = "stop_reason"
        )]
        reason_file: Option<std::path::PathBuf>,
        /// Clear the car's red-train strikes on this written diagnosis.
        /// It must name at least one failed train's gate-run the car rode by
        /// its FULL id; it is recorded verbatim with who looked and when.
        /// A file, so no shell sits between the prose and the record
        /// (backlog 2376b89e).
        #[arg(long)]
        diagnosis_file: Option<std::path::PathBuf>,
        /// Release a car held for its adversarial review on that
        /// review's verdict: the FULL id of the reviewer's agent-run,
        /// whose `boss review` recorded RELEASE at the car's current
        /// forge head. The release is recorded on the review step with
        /// the head, the review, who released it, when, and main — and
        /// the conductor boards the car only while its head is that
        /// head (backlog b7b02024, design 7cedfa29).
        ///
        /// THE RUN THAT BUILT THE CAR DOES NOT RELEASE IT, by this form or
        /// the bare one: a shell whose BOSS_AGENT_RUN is the car's
        /// agent_run (stamped by the green that filed or last refreshed
        /// it with a run) is refused before anything is written, and the
        /// refusal names the road around it (backlog b7b02024 car 3). A
        /// shell with no run is never refused. Every release, both
        /// forms, records beside who signed it whether it came from an
        /// agent's shell or a person's (agent_shell: CLAUDECODE set) and
        /// the run when one is exported (run). It does NOT tell a
        /// dispatched builder from the operator session: in the dev pod
        /// every agent shell shares one process's session markers
        /// (measured 2026-09-30), and the fix for that is per-actor
        /// credentials (design 7cedfa29 D7). What holds regardless: a
        /// review release needs a RELEASE verdict recorded by a run that
        /// is not the builder's, so a builder's self-release can only act
        /// on another run's verdict. A person who gated the car inside a
        /// run of his own runs step 3 below from a shell without that
        /// variable.
        ///
        /// A HUMAN ALONE, WITH NO AGENT RUNNING (DR rule 62dac114: no dead
        /// end on the operator's path), releases a review-held car in
        /// three commands — only the run that BUILT the car is refused:
        ///
        /// 1. boss job file --kind agent-run --title 'Review of <car> by <you>'   (prints the new run's full id)
        ///
        /// 2. BOSS_AGENT_RUN=<that id> boss review <car> --verdict release
        ///
        /// 3. boss release <car> --review <that id>
        ///
        /// The run opened in step 1 has no agent to report it, so the
        /// silence clock later closes it `died` and /it/crew shows it as
        /// such. That is expected, and says nothing about the release.
        /// Pinned end to end, as a human through the real jobs router, by
        /// `a_human_alone_releases_a_review_held_car_through_the_three_verbs`.
        #[arg(long, conflicts_with = "diagnosis_file")]
        review: Option<String>,
    },
    /// Record this run's review verdict on a car: RELEASE or CHANGES.
    ///
    /// Runs inside the reviewer's own run (`BOSS_AGENT_RUN`) and writes
    /// `review = {car, branch, reviewed_sha, verdict, findings, at, source_binding}`
    /// on that agent-run packet, with the sha read from the forge. It also
    /// records `findings_items`, `member_verdicts`, and `executor_binding` when present.
    /// The run that built the car is refused. A RELEASE is what `boss release <car>
    /// --review <run>` releases on (backlog b7b02024, design 7cedfa29).
    Review {
        /// The car: its branch, or 8+ characters of its id.
        car: String,
        /// `release` or `changes`.
        #[arg(long)]
        verdict: String,
        /// The review's findings, read from this file — no shell
        /// between the prose and the record (backlog 2376b89e).
        #[arg(long)]
        findings_file: Option<std::path::PathBuf>,
        /// TOML file with [[finding]] tables for CHANGES and [[prior]] answers to earlier blockers.
        /// A finding may include a class code (A–K or U) for the review study.
        /// Any other letter is refused with what each code means.
        #[arg(long)]
        findings_items_file: Option<std::path::PathBuf>,
        /// ITEM=release or ITEM=changes, using the item's full UUID.
        /// Repeat once per declared member when recording a multi-item review.
        #[arg(long, value_name = "ITEM=VERDICT")]
        member_verdict: Vec<String>,
    },
    /// Retire an item standing past triage onto its stale, duplicate or declined terminal.
    ///
    /// The door `boss triage` cannot be once triage is done (backlog
    /// 7506fced): it completes the ONE open step past triage whose row
    /// declares a `disposition` admitting the value — `build` or
    /// `measure` on a backlog-item — with the evidence, `--of` as
    /// `duplicate_of`, and `--landed-in` as `landed_in`. It refuses,
    /// before any write, while an open agent-run names the item, while
    /// the run the step names is not closed or cannot be read, and while
    /// an open car answers the item. A claim on the step is released in
    /// the same writes, its `released` record naming why, and the run
    /// edge cleared so no run is landed `delivered` by the completion.
    /// Reads the packet back and prints where it stands.
    Retire {
        /// The item: 8+ characters of its id, or the full uuid.
        item: String,
        /// `stale`, `duplicate` or `decline` — and the step's row must
        /// declare it (the refusal names what it does).
        disposition: String,
        /// What was measured. SINGLE-quote it: inside double quotes a
        /// backticked word is run by the shell and lands as a hole
        /// (backlog 2376b89e).
        #[arg(long, required_unless_present = "evidence_file")]
        evidence: Option<String>,
        /// The evidence, read from this file — no shell between the
        /// bytes and the record. Exclusive with --evidence.
        #[arg(long, conflicts_with = "evidence")]
        evidence_file: Option<std::path::PathBuf>,
        /// With `duplicate`: the packet this one duplicates (8+ characters
        /// of its id, or the full uuid). Recorded as `duplicate_of`.
        #[arg(long)]
        of: Option<String>,
        /// The commit that superseded the claim — a sha or ref the clone
        /// the verb runs in can resolve. Refused unless it is on the
        /// forge's main; recorded as its full sha under `landed_in`.
        #[arg(long, value_name = "COMMIT")]
        landed_in: Option<String>,
    },
    /// Step verbs that belong to no one protocol — today, the generic completion.
    Step {
        #[command(subcommand)]
        action: StepAction,
    },
}

/// The generic half of this module. A new step verb lands INSIDE this
/// enum rather than as another top-level variant: a group's action enum
/// touches no shared line, so two in-flight cars adding one merge clean
/// (the rule `main::Commands` states, 84f9fbc0).
#[derive(clap::Subcommand)]
pub enum StepAction {
    /// Complete any step, in the shape its Workflow row declares.
    ///
    /// The five specific verbs above cover five step kinds; this one
    /// covers the rest, and it is what the page march's ~94 completions
    /// go through. It reads the step's declared fields off the packet,
    /// REFUSES a name the row does not declare (the API would store it
    /// as an annotation and answer success), merges the writes over the
    /// step's own metadata rather than replacing it, judges the result
    /// by the registry's own validator before the round trip, and reads
    /// the packet back — a 204 is not evidence.
    Complete {
        /// The packet: 8+ characters of its id, or the full uuid.
        packet: String,
        /// The step's slug, as the Workflow row titles it (`measure`, `file`, `test`).
        #[arg(long)]
        step: String,
        /// One declared field: `--field name=value`, repeatable. Typed
        /// by what the row declares — a `number` is written as a
        /// number, an enum value is checked against its set, an
        /// `array`/`object` value is parsed as JSON. SINGLE-quote
        /// prose: inside double quotes a backticked word is run by the
        /// shell and lands as a hole (backlog 2376b89e).
        #[arg(long = "field", value_name = "NAME=VALUE")]
        field: Vec<String>,
        /// A field whose value is read from a file: `--field-file
        /// name=PATH`, repeatable. The door for a long body — the
        /// march's `controls_md`, `needs_md`, `gaps_md` are whole
        /// documents — with no shell between the bytes and the record.
        #[arg(long = "field-file", value_name = "NAME=PATH")]
        field_file: Vec<String>,
    },
    /// Nominate an executor for a READY step without claiming or releasing it.
    Nominate {
        packet: String,
        #[arg(long)]
        step: String,
        #[arg(long)]
        assignee: String,
        /// Why this executor is requested. Recorded as intent, even if a claim wins the race.
        #[arg(long)]
        why: String,
    },
    /// Ask a PERSON for a READY step: their own queue holds it, with the ask they read.
    ///
    /// Writes `human_presentation` {ask, why_person, action, after} and
    /// the `nomination_requested` record in one merge-door write, then
    /// puts the step in the person's queue (assignee), and reads it back.
    /// The assignment rule tells the person once. An agent may ask; it
    /// never answers: no status, no declared field, nothing signed as the
    /// person. Refuses an agent addressee, a step not READY, a human_only
    /// row and a step already carrying a different ask (backlog bf04cfca).
    AskHuman(ask_human::AskHumanArgs),
    /// Hand a claimed step back to its station: `ready`, unassigned, no run named.
    ///
    /// The door for a step whose executor never came back and which no
    /// rule can free — a step claimed before the run edge existed
    /// names nobody, so `an-abandoned-step-is-reclaimed-when-its-run-died`
    /// leaves it alone permanently and correctly (backlog e871febf).
    /// Refuses a step nobody holds, records `--why` on the step, and
    /// reads the packet back.
    ///
    /// THE OPERATOR IS THE GUARD. The clock rule releases only after a
    /// run is recorded dead and a further bound has passed, because a
    /// reclaim is the one move that can put two executors on one step.
    /// This verb releases on your word and checks nothing about who
    /// might still be building — read the run first.
    Release {
        /// The packet: 8+ characters of its id, or the full uuid.
        packet: String,
        /// The step's slug, as the Workflow row titles it (`build`, `measure`).
        #[arg(long)]
        step: String,
        /// Why it is being taken back. Recorded verbatim under
        /// `released`, and it is the only thing that tells the next
        /// reader this step came free by a hand. SINGLE-quote it:
        /// inside double quotes a backticked word is run by the shell
        /// and lands as a hole (backlog 2376b89e).
        #[arg(long)]
        why: String,
        /// On a held car's review step: take this review run's standing
        /// verdict off it as well, by the run's FULL id. Without it the
        /// server refuses a release that would undo a review (backlog
        /// d13c6642). To let the car board, `boss release` the CAR instead.
        #[arg(long, value_name = "RUN")]
        detach_verdict: Option<String>,
    },
    /// Hand READY steps named to one agent back to their station's queue, unassigned.
    ///
    /// A NOMINATION IS NOT A CLAIM. Until backlog e1eaf72b (train #1713,
    /// 2026-11-12) the dispatcher's matchmaker named every ready agent
    /// step to one executor, and ~1078 ready backlog-item steps still
    /// stand at a name. David, 2026-11-11: "Work is supposed to sit at
    /// the admission queue of a station now, not at a name." `boss step
    /// release` hands back a step somebody HOLDS and refuses a ready one,
    /// so this is the door for a name nobody claimed (backlog b42b4a8c).
    /// Which executor takes the step next is the station's — resolved
    /// from the tree at the claim door (design 305cf4ce) — not this verb's.
    ///
    /// The cohort is the READY steps named to `--holder` (any spelling the
    /// agents registry ties to it) on the open packets of `--kind`, or on
    /// one `--packet`, narrowed by `--step`. A step is REFUSED when it is
    /// claimed (`boss step release` is its door) or names a run still
    /// open (an executor dispatched to it and not yet arrived). Each
    /// unnamed step records `released` {why, by, at, from, from_run}
    /// through the merge door, loses its name through an assignee-only
    /// PUT, and is read back. After the pass the cohort is read once
    /// more, and a step named again fails the verb: that is a dispatcher
    /// still nominating, which e1eaf72b retired.
    ///
    /// THE OPERATOR IS THE GUARD, as for `release`: run --dry-run first.
    Unname(UnnameArgs),
}

/// `boss step unname`'s cohort and reason (backlog b42b4a8c).
#[derive(clap::Args, Debug, Clone)]
pub struct UnnameArgs {
    /// The packet kind whose open packets are read (`backlog-item`,
    /// `ship-a-change`, ...). Required unless `--packet` names one.
    #[arg(long, required_unless_present = "packet")]
    pub kind: Option<String>,
    /// Only steps with this slug (`build`, `triage`).
    #[arg(long)]
    pub step: Option<String>,
    /// The agent the steps are named to — an id or any alias the agents
    /// registry holds. Required: a pass never takes every holder, and a
    /// person (no agents-registry row) is refused, because a person's
    /// nomination is a person's to hand back.
    #[arg(long)]
    pub holder: String,
    /// One packet: 8+ characters of its id, or the full uuid.
    #[arg(long)]
    pub packet: Option<String>,
    /// Why the names are taken off. Recorded verbatim under `released`
    /// on every step. SINGLE-quote it: inside double quotes a backticked
    /// word is run by the shell and lands as a hole (backlog 2376b89e).
    #[arg(long)]
    pub why: String,
    /// Print the cohort by (kind, step, holder) and how each step would
    /// be judged; write nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Take at most this many cohort steps in this pass.
    #[arg(long)]
    pub limit: Option<usize>,
}

pub async fn dispatch(cmd: Cmd) -> Result<()> {
    let wire = Wire::live()?;
    match cmd {
        Cmd::Triage {
            item,
            disposition,
            evidence,
            evidence_file,
            of,
            company_outcome,
            trust_boundary,
            trust_reason,
        } => {
            let evidence = crate::prose::text_or_file(
                "--evidence",
                "--evidence-file",
                evidence,
                evidence_file.as_deref(),
            )?;
            // Judged against the list HERE, before anything is read or
            // written: an area the list does not hold costs one line.
            let mark = match (trust_boundary, trust_reason) {
                (Some(area), Some(why)) => {
                    let areas = crate::trust_boundary::read_areas_for_the_verb()?;
                    Some(
                        crate::trust_boundary::mark(&areas, &area, &why)
                            .map_err(|e| anyhow!("{e}"))?,
                    )
                }
                _ => None,
            };
            triage(
                &wire,
                &item,
                &disposition,
                &evidence,
                of.as_deref(),
                TriageLabels {
                    mark: mark.as_ref(),
                    company_outcome: company_outcome.as_deref(),
                },
            )
            .await
        }
        Cmd::Mark {
            item,
            trust_boundary,
            trust_reason,
            trust_reason_file,
        } => {
            let why = crate::prose::text_or_file(
                "--trust-reason",
                "--trust-reason-file",
                trust_reason,
                trust_reason_file.as_deref(),
            )?;
            let areas = crate::trust_boundary::read_areas_for_the_verb()?;
            mark_trust_boundary(&wire, &item, &areas, &trust_boundary, &why).await
        }
        Cmd::Fold {
            design,
            change,
            change_file,
            folded_into,
        } => {
            let change = crate::prose::text_or_file(
                "--change",
                "--change-file",
                change,
                change_file.as_deref(),
            )?;
            fold(&wire, &design, &change, folded_into.as_deref()).await
        }
        Cmd::Hold {
            car,
            reason,
            car_stop: true,
            ..
        } => write_car_stop(&wire, &car, &reason, true).await,
        Cmd::Hold {
            car,
            reason,
            releaser,
            car_stop: false,
        } => hold_reserved(&wire, &car, &reason, releaser.as_deref()).await,
        Cmd::Release {
            car,
            car_stop: true,
            reason,
            reason_file,
            ..
        } => {
            let reason = crate::prose::text_or_file(
                "--reason",
                "--reason-file",
                reason,
                reason_file.as_deref(),
            )?;
            write_car_stop(&wire, &car, &reason, false).await
        }
        Cmd::Release {
            car,
            diagnosis_file: None,
            review: Some(review),
            car_stop: false,
            ..
        } => {
            crate::review_verdict::release(
                &wire,
                &car,
                &review,
                &Releaser::from_env(),
                crate::review_verdict::forge_sha,
            )
            .await
        }
        Cmd::Release {
            car,
            diagnosis_file: None,
            review: None,
            car_stop: false,
            ..
        } => hold_as(&wire, &car, None, &Releaser::from_env()).await,
        Cmd::Review {
            car,
            verdict,
            findings_file,
            findings_items_file,
            member_verdict,
        } => {
            let findings = match findings_file {
                Some(p) => crate::prose::text_or_file(
                    "--findings-file",
                    "--findings-file",
                    None,
                    Some(p.as_path()),
                )?,
                None => String::new(),
            };
            let findings_items = findings_items_file
                .as_deref()
                .map(|path| {
                    std::fs::read_to_string(path).with_context(|| {
                        format!("reading --findings-items-file {}", path.display())
                    })
                })
                .transpose()?;
            let run = std::env::var(crate::gate::AGENT_RUN_ENV).ok();
            crate::review_verdict::record(
                &wire,
                &car,
                crate::review_verdict::ReviewJudgment {
                    verdict: &verdict,
                    findings: &findings,
                    findings_items: findings_items.as_deref(),
                    member_verdicts: &member_verdict,
                },
                run.as_deref(),
                crate::review_verdict::forge_sha,
            )
            .await
        }
        Cmd::Release {
            car,
            diagnosis_file: Some(path),
            ..
        } => {
            let diagnosis = crate::prose::text_or_file(
                "--diagnosis-file",
                "--diagnosis-file",
                None,
                Some(path.as_path()),
            )?;
            crate::strike_release::release_struck(&wire, &car, &diagnosis, &Releaser::from_env())
                .await
        }
        Cmd::Retire {
            item,
            disposition,
            evidence,
            evidence_file,
            of,
            landed_in,
        } => {
            let evidence = crate::prose::text_or_file(
                "--evidence",
                "--evidence-file",
                evidence,
                evidence_file.as_deref(),
            )?;
            // The commit is proved landed HERE, before the packet is
            // read: a sha the forge's main does not hold costs one line.
            let landed = landed_in
                .map(|given| retire::landed_on_forge_main(std::path::Path::new("."), &given))
                .transpose()?;
            retire::retire(
                &wire,
                &item,
                &disposition,
                &evidence,
                of.as_deref(),
                landed.as_deref(),
            )
            .await
        }
        Cmd::Step { action } => match action {
            StepAction::Complete {
                packet,
                step,
                field,
                field_file,
            } => {
                let given = given_values(&field, &field_file)?;
                complete(&wire, &packet, &step, &given).await
            }
            StepAction::Nominate {
                packet,
                step,
                assignee,
                why,
            } => nominate_step(&wire, &packet, &step, &assignee, &why).await,
            StepAction::AskHuman(args) => ask_human::ask_human(&wire, &args).await,
            StepAction::Release {
                packet,
                step,
                why,
                detach_verdict,
            } => release_step(&wire, &packet, &step, &why, detach_verdict.as_deref()).await,
            StepAction::Unname(args) => {
                let done = unname_steps(&wire, &args).await?;
                print_unnamed(&args, &done);
                if !done.failed.is_empty() {
                    bail!(
                        "{} step(s) did not read back unnamed — the pass stopped",
                        done.failed.len()
                    );
                }
                Ok(())
            }
        },
    }
}

async fn write_car_stop(wire: &Wire, car: &str, reason: &str, placing: bool) -> Result<()> {
    wire.caller_id()
        .context("a car operator stop change must name its operator")?;
    let packet = wire.car(car).await?;
    let id = crate::envelope::job_id(&packet).context("the car has no id")?;
    let body = if placing {
        json!({"action": "place", "reason": reason})
    } else {
        let stop = packet["metadata"][boss_jobs::car::OPERATOR_STOP]["id"]
            .as_str()
            .context("the car has no readable operator stop identity to lift")?;
        json!({"action": "lift", "stop": stop, "reason": reason})
    };
    let receipt = wire
        .call(
            reqwest::Method::POST,
            &format!("/api/jobs/{id}/operator-stop"),
            Some(body),
        )
        .await?
        .context("the car stop door returned no receipt")?;
    let event = receipt["event_id"]
        .as_str()
        .context("the car stop door returned no event identity")?;
    println!("{}", car_stop_line(id, placing, event));
    Ok(())
}

/// What a car stop's success line says. A placed one names what it cannot
/// know: a train writes down its consist only once it is assembled, so one
/// being assembled now may already carry the car, and the conductor's last
/// look then stops that whole train (review f2a36c58 F6).
fn car_stop_line(id: &str, placed: bool, event: &str) -> String {
    if placed {
        format!(
            "car {id}: operator stop placed, event {event}. A train being assembled now may \
             already carry this car; that whole train then waits until the stop is lifted or \
             the train is cancelled"
        )
    } else {
        format!("car {id}: operator stop lifted, event {event}")
    }
}

#[cfg(test)]
#[path = "steps_car_stop_tests.rs"]
mod car_stop_tests;

// ----------------------------------------------------------------------
// The pure core: which step, which fields, what body, what standing.
// ----------------------------------------------------------------------

/// A field as the Workflow row declared it, read off the materialised
/// step (`Step.fields`, `boss_core::job::StepField`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Field {
    pub name: String,
    pub field_type: String,
    pub required: bool,
}

/// The step's declared completion contract, in the row's own order.
pub(crate) fn declared_fields(step: &Value) -> Vec<Field> {
    step.get("fields")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|f| {
            Some(Field {
                name: f.get("name")?.as_str()?.to_string(),
                field_type: f
                    .get("field_type")
                    .and_then(Value::as_str)
                    .unwrap_or("string")
                    .to_string(),
                required: f.get("required").and_then(Value::as_bool).unwrap_or(false),
            })
        })
        .collect()
}

/// The fields a step's KIND declares, on top of its row's.
///
/// TWO VALIDATORS HAD TO AGREE AND DID NOT (backlog b1e87213). The API
/// judges a completion against the StepType's schema AND the row's;
/// this verb judged it against the row alone. So `checklist` — whose
/// kind requires an `items` array and whose three uses in the platform
/// bundle declare it in no row at all — could not be completed through
/// this door in either direction: the API refused the body without
/// `items`, and the verb refused to send `items` because the row did
/// not name it.
///
/// Measured cost, 2026-09-21: publish-to-github packet 7d5c9051 sat at
/// `measure` from 2026-09-20, the daily publish rule guards on `NOT
/// open_publish_exists`, and so one uncompletable step suppressed the
/// public mirror's publish entirely — 455 commits behind by the time
/// anyone reached for the door. It read as nobody having worked the
/// packet. It was a door that could not be opened.
///
/// The row WINS on a name collision: a row may narrow a kind's field
/// (a tighter enum, a required that the kind leaves optional), and the
/// row is the more specific contract.
pub(crate) fn with_kind_fields(row: Vec<Field>, kind_fields: Vec<Field>) -> Vec<Field> {
    let mut out = row;
    for f in kind_fields {
        if !out.iter().any(|d| d.name == f.name) {
            out.push(f);
        }
    }
    out
}

/// The StepType registry's fields for one kind, off `GET
/// /api/jobs/step-types`. An unknown kind contributes nothing — the
/// API is still the judge, and a verb that invented a contract the
/// registry does not hold would be the defect one layer over.
pub(crate) fn kind_fields(step_types: &Value, kind: &str) -> Vec<Field> {
    let rows = step_types
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| step_types.as_array());
    rows.into_iter()
        .flatten()
        .find(|t| t.get("kind").and_then(Value::as_str) == Some(kind))
        .map(declared_fields)
        .unwrap_or_default()
}

/// The values an enum field admits — `a|b|c` is the registry's enum
/// spelling (`step_registry::validate_field_type`); anything without a
/// pipe is a scalar type, not an enum.
pub(crate) fn enum_values(field_type: &str) -> Option<Vec<&str>> {
    field_type
        .contains('|')
        .then(|| field_type.split('|').map(str::trim).collect())
}

fn short(packet: &Value) -> String {
    crate::train::id8(crate::envelope::job_id(packet).unwrap_or("?"))
}

fn kind_of(packet: &Value) -> &str {
    packet.get("kind").and_then(Value::as_str).unwrap_or("?")
}

fn status_of(step: &Value) -> &str {
    step.get("status").and_then(Value::as_str).unwrap_or("?")
}

fn is_open(step: &Value) -> bool {
    matches!(status_of(step), "ready" | "active")
}

/// Who holds a step: its assignee, else the role it waits on, else
/// nobody — the same three readings `boss job get` prints per row.
pub(crate) fn holder(step: &Value) -> String {
    let line = crate::envelope::step_line(step);
    match (line.assignee, line.authority_role) {
        (Some(who), _) => who,
        (None, Some(role)) => format!("role {role} (unassigned)"),
        (None, None) => "nobody".to_string(),
    }
}

/// Where the packet stands: every open step with its holder, or the
/// terminal it closed on. Prose a person reads after a completion.
pub(crate) fn standing(packet: &Value) -> String {
    let open: Vec<String> = crate::envelope::steps(packet)
        .into_iter()
        .filter(|s| is_open(s))
        .map(|s| {
            format!(
                "`{}` ({}) held by {}",
                s.get("spec_slug").and_then(Value::as_str).unwrap_or("?"),
                status_of(s),
                holder(s)
            )
        })
        .collect();
    if !open.is_empty() {
        return format!("now at {}", open.join(", "));
    }
    match packet.get("status").and_then(Value::as_str) {
        Some("closed" | "cancelled") => format!(
            "closed — outcome {}",
            packet
                .pointer("/metadata/outcome")
                .and_then(Value::as_str)
                .unwrap_or("unrecorded")
        ),
        _ => "no step is open".to_string(),
    }
}

/// The `slug` step, ready or active — the one a completion may write
/// to. Refused otherwise, naming where the packet stands instead, so
/// the operator is not sent to `boss job get` to learn it.
pub(crate) fn open_step<'a>(packet: &'a Value, slug: &str) -> Result<&'a Value, String> {
    let step = crate::envelope::step_named(packet, slug, is_open)?.ok_or_else(|| {
        format!(
            "packet {} ({}) has no `{slug}` step — {}",
            short(packet),
            kind_of(packet),
            standing(packet)
        )
    })?;
    if is_open(step) {
        Ok(step)
    } else {
        Err(format!(
            "packet {}'s `{slug}` is {} — {}",
            short(packet),
            status_of(step),
            standing(packet)
        ))
    }
}

/// The step's metadata as it will STAND once `writes` are merged onto
/// it — what the registry judges at done, and so what
/// [`contract_check`] judges before the round trip. A view, never a
/// body: nothing sends it.
pub(crate) fn as_it_will_stand(step: &Value, writes: &Map<String, Value>) -> Value {
    let mut md = step
        .get("metadata")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    md.extend(writes.iter().map(|(k, v)| (k.clone(), v.clone())));
    Value::Object(md)
}

/// The completion's SECOND write: the status alone. No `metadata` key,
/// so the PUT has nothing to replace and nothing to drop.
pub(crate) fn completed_status() -> Value {
    json!({ "status": "completed" })
}

/// The text fields a triage row may declare for its measurement, in
/// preference order: `evidence` (backlog-item) and `finding`
/// (user-feedback). The row decides which one is written.
const EVIDENCE_FIELDS: [&str; 2] = ["evidence", "finding"];

/// What `boss triage` writes, decided against the step's declared
/// fields — pure, so every refusal is pinned by name.
pub(crate) fn triage_writes(
    step: &Value,
    disposition: &str,
    evidence: &str,
    duplicate_of: Option<&str>,
) -> Result<Map<String, Value>, String> {
    let fields = declared_fields(step);
    let names = || {
        fields
            .iter()
            .map(|f| f.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let route = fields
        .iter()
        .find(|f| f.name == "disposition")
        .ok_or_else(|| {
            format!(
                "this triage step declares no `disposition` field (it declares: {}) — \
                 nothing here can complete it",
                names()
            )
        })?;
    let allowed = enum_values(&route.field_type).ok_or_else(|| {
        format!(
            "the row declares `disposition` as `{}`, not an enum — refusing to guess a route",
            route.field_type
        )
    })?;
    if !allowed.contains(&disposition) {
        return Err(format!(
            "`{disposition}` is not a disposition this row declares — one of [{}]",
            allowed.join(", ")
        ));
    }
    let text = EVIDENCE_FIELDS
        .iter()
        .find(|name| fields.iter().any(|f| f.name == **name))
        .ok_or_else(|| {
            format!(
                "this triage step declares no text field for the measurement (looked for \
                 {}; it declares: {}) — refusing to invent one",
                EVIDENCE_FIELDS.join(" or "),
                names()
            )
        })?;
    if evidence.trim().is_empty() {
        return Err(format!(
            "--evidence is blank — `{text}` is what the next reader measures against, and a \
             disposition with nothing behind it is the class B write this verb exists to stop"
        ));
    }
    let mut writes = Map::new();
    writes.insert("disposition".into(), json!(disposition));
    writes.insert((*text).into(), json!(evidence.trim()));
    match (disposition == "duplicate", duplicate_of) {
        (true, Some(of)) => {
            writes.insert("duplicate_of".into(), json!(of));
        }
        (true, None) => {
            return Err(
                "`duplicate` needs --of <packet>: the original this one duplicates is \
                        recorded as `duplicate_of`, and a duplicate that names nothing sends \
                        the next reader hunting for it"
                    .to_string(),
            );
        }
        (false, Some(_)) => {
            return Err(format!(
                "--of only accompanies `duplicate` — `{disposition}` records no original"
            ));
        }
        (false, None) => {}
    }
    Ok(writes)
}

/// The anchors the design's review still owes an answer: every
/// `questions[].anchor` with no `resolutions[]` entry of the same
/// anchor — the `covers = "questions"` contract, read the way the row
/// states it.
pub(crate) fn open_anchors(review: &Value) -> Vec<String> {
    let anchors = |key: &str| -> Vec<String> {
        review
            .pointer(&format!("/metadata/{key}"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|q| q.get("anchor").and_then(Value::as_str))
            .map(str::to_string)
            .collect()
    };
    let resolved = anchors("resolutions");
    anchors("questions")
        .into_iter()
        .filter(|a| !resolved.contains(a))
        .collect()
}

/// The `fold` step a design may be folded at. A fold is `ready_when =
/// steps.review.done`, so a pending fold means the review is not done —
/// and the refusal names the anchors still open rather than the fold's
/// status, because the anchors are what the operator goes to answer.
pub(crate) fn foldable(packet: &Value) -> Result<&Value, String> {
    match open_step(packet, "fold") {
        Ok(step) => Ok(step),
        Err(refusal) => {
            let review = crate::envelope::steps(packet)
                .into_iter()
                .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some("review"));
            match review {
                Some(r) if !matches!(status_of(r), "completed" | "skipped") => {
                    let open = open_anchors(r);
                    Err(format!(
                        "design {}'s review is {} — {}",
                        short(packet),
                        status_of(r),
                        if open.is_empty() {
                            "its questions are all answered but the review step is not \
                             completed; complete it on the design review page (/engineering/architecture) first"
                                .to_string()
                        } else {
                            format!(
                                "{} question(s) still open: {}. Decide them on the design review page (/engineering/architecture) first",
                                open.len(),
                                open.join(", ")
                            )
                        }
                    ))
                }
                _ => Err(refusal),
            }
        }
    }
}

/// What `boss fold` writes: `fold_change`, and `folded_into` when the
/// row declares it.
///
/// THE ROW DECIDES, NOT THE FLAG (backlog aaf85ca2). `folded_into`
/// arrives in a later design-doc version, and an in-flight packet stays
/// pinned to the version it was admitted under — so this one verb must
/// complete a fold on a row that declares the field and on one that
/// does not. Writing a field the row never declared would be refused at
/// completion; refusing to fold an older packet would strand it.
pub(crate) fn fold_writes(
    step: &Value,
    change: &str,
    folded_into: Option<&str>,
) -> Result<Map<String, Value>, String> {
    let fields = declared_fields(step);
    if !fields.iter().any(|f| f.name == "fold_change") {
        return Err(format!(
            "this fold step declares no `fold_change` field (it declares: {}) — nothing here \
             can complete it",
            fields
                .iter()
                .map(|f| f.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if change.trim().is_empty() {
        return Err(
            "--change is blank — 'nothing' is a legitimate fold and still has to be \
                    written down with its reason; that is the whole point of the step"
                .to_string(),
        );
    }
    let mut writes = Map::new();
    writes.insert("fold_change".into(), json!(change.trim()));
    if fields.iter().any(|f| f.name == "folded_into") {
        let landed = folded_into.unwrap_or("").trim();
        if landed.is_empty() {
            return Err(
                "--folded-into is blank, and this fold step declares the field — write \
                 where the settled material landed (the file and section, or the car \
                 that carried it), or `none` when the fold changed nothing. It is the \
                 only place that tie is recorded: the terminal has no field for it, and \
                 filing time cannot know it"
                    .to_string(),
            );
        }
        writes.insert("folded_into".into(), json!(landed));
    }
    Ok(writes)
}

/// The review step a hold goes on — open, because a hold on a car past
/// review is a note on a terminal step (the API refuses it, 409) and a
/// hold on a car not yet gated has nothing to brake.
///
/// The rule is core's (`boss_jobs::car_release::holdable`), the one the
/// release door asks (backlog ed8e5c85). This verb adds where the car
/// stands when the review is closed.
pub(crate) fn holdable(car: &Value) -> Result<&Value, String> {
    boss_jobs::car_release::holdable(car).map_err(|why| {
        if boss_jobs::car_release::review_step(car).is_some() {
            format!("{why}; {}", standing(car))
        } else {
            why
        }
    })
}

/// The merge-door body that puts the hold on — the marker in the one
/// shape `stranded::marked` reads (a non-blank string), over the
/// review step whose metadata is `review_md`. The `hold` key, plus a
/// `hold_sha` deleted when a release already lifted the hold it names,
/// so this hold does not read as judged at that head (backlog 6c463c66,
/// `boss_jobs::car::hold_body`). Every other key on the review step is
/// untouched by construction.
pub(crate) fn hold_patch(review_md: &Value, reason: &str) -> Value {
    boss_jobs::car::hold_body(review_md, reason)
}

/// The merge-door body that takes the hold and operator STOP OFF — keys DELETED (an
/// explicit null deletes at the merge door), not falsed. `marked`
/// reads `false`/`""` as released too, but a released car that still
/// carries the key reads as "held then released" to every eye that is
/// not that function.
///
/// Through the merge door since e39a9d2a: release used to PUT the
/// review step's metadata with `hold` left out, clearing by OMISSION —
/// the one writer the step PUT's drop refusal was measured to break
/// (refused_2026_09_23 on that packet). The PUT now refuses any
/// metadata body; clearing on purpose is a null here.
pub(crate) fn release_patch_body() -> Value {
    json!({ "hold": Value::Null, boss_jobs::car::OPERATOR_STOP: Value::Null })
}

/// What a BARE release tells the operator. A hold judged at a head
/// (`hold_sha`, a review hold) is not released by clearing the marker:
/// the conductor boards such a car only on a release that names a
/// review whose verdict is RELEASE at its current head, and holds it
/// again otherwise (backlog b7b02024, design 7cedfa29 D6). The write is
/// not refused for that — only the car's builder run is (car 3) — but
/// it is not left to be discovered at the next tick.
pub(crate) fn bare_release_note(review: &Value) -> String {
    let judged = review
        .pointer(&format!("/metadata/{}", boss_jobs::car::HOLD_SHA))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    if judged {
        "this was a REVIEW hold (it records hold_sha): the conductor holds the car again at \
         the next tick unless a review releases it — `boss review <car> --verdict release` \
         inside the reviewer's run, then `boss release <car> --review <that run's full id>`"
            .to_string()
    } else {
        "it boards at the next tick".to_string()
    }
}

// ----------------------------------------------------------------------
// The wire: one signed client, the reads and the read-backs.
// ----------------------------------------------------------------------

/// The jobs API as these verbs speak to it: one base, one caller. The
/// caller is a VALUE here, not read from the environment inside every
/// call, so a test can hand in a named actor and drive the whole
/// verb against a stub socket without touching the process env.
pub(crate) struct Wire {
    http: crate::machine_http::MachineClient,
    base: String,
    caller: Option<identity::Caller>,
    hold_now: fn() -> Option<chrono::DateTime<chrono::Utc>>,
}

impl Wire {
    /// A post-collection hold cannot change a train's assembled consist.
    /// Read the original open trains, not a car's possibly stale train hint.
    /// An unread or incomplete census is not permission to claim protection.
    pub(crate) async fn refuse_collected_car(&self, car: &Value, action: &str) -> Result<()> {
        let car_id = car
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .context("the car has no id")?;
        let trains = crate::train::list_original_attempts(|offset| async move {
            self.call(
                reqwest::Method::GET,
                &format!("/api/jobs?kind=pr-train&status=open&full=true&limit=100&offset={offset}"),
                None,
            )
            .await
        })
        .await?;
        for train in trains {
            if train.get("kind").and_then(Value::as_str) != Some("pr-train") {
                bail!("the open-train census returned a different packet kind");
            }
            match train.get("status").and_then(Value::as_str) {
                Some("open") => {}
                Some("closed" | "cancelled") => continue,
                _ => bail!("the open-train census returned an unreadable status"),
            }
            let Some(boarded) = train.pointer("/metadata/boarded_jobs") else {
                continue;
            };
            let boarded = boarded
                .as_array()
                .context("an open train has unreadable boarded_jobs")?;
            if boarded.iter().any(|id| !id.is_string()) {
                bail!("an open train has unreadable boarded car identities");
            }
            if boarded.iter().any(|id| id.as_str() == Some(car_id)) {
                let train_id = train
                    .get("id")
                    .and_then(Value::as_str)
                    .context("the collecting train has no id")?;
                // The one verdict here, typed so a station pull passes the
                // review over; every census refusal above judged nothing
                // (review 487bd417 B1, backlog 68d70af5).
                return Err(crate::dispatch::StepRefusal(format!(
                    "{action} refused: car {car_id} is already collected by open train {train_id}; \
                    its assembled consist cannot be held or claimed for pre-boarding review here"
                ))
                .into());
            }
        }
        Ok(())
    }

    /// The live one: the system of record `BOSS_JOBS_URL` names and the
    /// actor `BOSS_ACTOR` (or the actor file) names.
    pub(crate) fn live() -> Result<Self> {
        Self::at(
            crate::sor_client::resolve_jobs_base(None)?,
            identity::caller(),
        )
    }

    pub(crate) fn at(base: String, caller: Option<identity::Caller>) -> Result<Self> {
        Ok(Self {
            http: crate::sor_client::machine_client()?,
            base,
            caller,
            hold_now: || Some(boss_clock_client::wall_now()),
        })
    }

    /// One signed call. `pub(crate)` since 13d1fff3: the cadence
    /// write verbs speak through this same wire rather than a copy.
    pub(crate) async fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        payload: Option<Value>,
    ) -> Result<Option<Value>> {
        let signature = identity::signature_for(&method, path, self.caller.clone());
        crate::sor_client::api_at_signed(&self.http, &self.base, method, path, payload, signature)
            .await
    }

    /// [`Self::call`] answering a refusal's status and body rather than
    /// an error, so a caller can tell a judged 409 — the conditional
    /// metadata door's "the row moved under you" — from a failure
    /// (backlog f4b0ad41, review f9707c00). Redirects stay refused.
    pub(crate) async fn call_answering(
        &self,
        method: reqwest::Method,
        path: &str,
        payload: Option<Value>,
    ) -> Result<(reqwest::StatusCode, Vec<u8>)> {
        let signature = identity::signature_for(&method, path, self.caller.clone());
        crate::sor_client::api_response_at_signed_with(
            &self.http,
            &self.base,
            method,
            path,
            payload,
            signature,
            &[],
        )
        .await
    }

    /// [`Self::call`] carrying the keys this write judged, which the
    /// step merge door lands only on a row that still reads so (backlog
    /// cd1f68c6). Reached through
    /// [`crate::car_retire::patch_step_metadata_expecting`].
    pub(crate) async fn call_expecting(
        &self,
        method: reqwest::Method,
        path: &str,
        payload: Option<Value>,
        expect: &serde_json::Map<String, Value>,
    ) -> Result<Option<Value>> {
        let signature = identity::signature_for(&method, path, self.caller.clone());
        let judged = crate::sor_client::expectation_value(expect)?;
        crate::sor_client::api_at_signed_with(
            &self.http,
            &self.base,
            method,
            path,
            payload,
            signature,
            &[(boss_jobs::step_metadata_write::EXPECT_HEADER, judged)],
        )
        .await
    }

    /// Read an original record without turning an outage or policy refusal
    /// into absence. Only the endpoint's actual HTTP404 denotes no record.
    pub(crate) async fn immutable_record(
        &self,
        job: uuid::Uuid,
        step: uuid::Uuid,
        key: &str,
    ) -> Result<Option<boss_jobs::first_record::FirstRecord>> {
        if job.is_nil()
            || step.is_nil()
            || key.is_empty()
            || !key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        {
            bail!("invalid immutable record resource");
        }
        let path = format!("/api/jobs/{job}/steps/{step}/records/{key}");
        let signer = self.signer(&reqwest::Method::GET, &path)?;
        let user = identity::header(&signer);
        let response = crate::train::send_through_a_roll(&format!("jobs api GET {path}"), || {
            self.http
                .request(reqwest::Method::GET, format!("{}{path}", self.base))
                .header("x-boss-user", user.as_str())
                .header("content-type", "application/json")
        })
        .await?;
        let status = response.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if status.is_redirection() {
            bail!("immutable record GET {path}: {status}; redirects are refused");
        }
        let body = response
            .text()
            .await
            .context("reading the immutable record response")?;
        if !status.is_success() {
            bail!("immutable record GET {path}: {status}: {body}");
        }
        let record: boss_jobs::first_record::FirstRecord = serde_json::from_str(&body)
            .context("the immutable record response is empty or malformed")?;
        crate::review_verdict::immutable_record_resource(&record, job, step, key)?;
        Ok(Some(record))
    }

    /// The StepType registry, as the API's own validator reads it.
    /// Read fresh rather than compiled in: a kind's fields are
    /// registry data and a second copy here would be the drift 9a is
    /// written against.
    async fn step_types(&self) -> Result<Value> {
        self.call(reqwest::Method::GET, "/api/jobs/step-types", None)
            .await?
            .context("the step-type registry read back empty")
    }

    pub(crate) async fn packet(&self, id: &str) -> Result<Value> {
        self.call(reqwest::Method::GET, &format!("/api/jobs/{id}"), None)
            .await?
            .with_context(|| format!("packet {id} read back empty"))
    }

    /// Every open packet of `kind` (or of any kind), paged on `total`
    /// so a packet opened days ago is not left off page one
    /// (a-limit-is-not-a-filter).
    async fn open_rows(&self, kind: Option<&str>) -> Result<Vec<Value>> {
        let kind_q = kind.map(|k| format!("kind={k}&")).unwrap_or_default();
        crate::train::list_all_pages(|offset| {
            let path = format!(
                "/api/jobs?{kind_q}status=open&limit={}&offset={offset}",
                crate::train::PAGE_LIMIT
            );
            async move { self.call(reqwest::Method::GET, &path, None).await }
        })
        .await
    }

    /// A packet reference — the full uuid, or 8+ characters of it —
    /// resolved among the OPEN packets of `kind`, then read fresh by
    /// id. Open only: every step these verbs write to is open, and the
    /// `--of` original a duplicate names is almost always open too — a
    /// closed one takes its full uuid, which the refusal says.
    pub(crate) async fn resolve(&self, given: &str, kind: Option<&str>) -> Result<Value> {
        let id = if crate::job::looks_like_uuid(given) {
            given.to_string()
        } else {
            let rows = self.open_rows(kind).await?;
            crate::job::resolve(&rows, given)
                .map_err(|e| anyhow!("{e} (open packets only — a closed one takes its full uuid)"))?
                .get("id")
                .and_then(Value::as_str)
                .context("matched a packet with no id")?
                .to_string()
        };
        self.packet(&id).await
    }

    /// The one car for `given` — its branch or 8+ characters of its id
    /// — resolved the way `boss prove` resolves one (`prove::find_car`,
    /// live cars only), over every open car.
    pub(crate) async fn car(&self, given: &str) -> Result<Value> {
        let cars = self.open_rows(Some("ship-a-change")).await?;
        let car = crate::prove::find_car(&cars, given, crate::prove::Eligible::Live)?;
        let id = crate::envelope::job_id(car).context("matched a car with no id")?;
        self.packet(id).await
    }

    /// Who this wire signs as, for a record that names the hand rather
    /// than only the write. `None` is possible in shape only: an
    /// unnamed write is refused before it goes (`identity`).
    pub(crate) fn caller_id(&self) -> Option<&str> {
        self.caller.as_ref().map(|c| c.id.as_str())
    }

    /// The id a call of this method on this path is signed with — or
    /// the refusal an unnamed write gets, before anything is sent. What
    /// `identity::sign` answers from the environment, answered from
    /// this wire's caller.
    pub(crate) fn signer(&self, method: &reqwest::Method, path: &str) -> Result<String> {
        identity::apply(identity::signature_for(method, path, self.caller.clone()))
    }

    /// The step's MERGE door: keys land one at a time and an explicit
    /// null DELETES one. The only door that writes a key at all: the
    /// PUT below refuses any metadata body (e39a9d2a).
    async fn patch_step_metadata(&self, job_id: &str, step_id: &str, body: Value) -> Result<()> {
        self.call(
            reqwest::Method::PATCH,
            &format!("/api/jobs/{job_id}/steps/{step_id}/metadata"),
            Some(body),
        )
        .await
        .map(|_| ())
    }

    /// The JOB's merge door, `PATCH /api/jobs/{id}/metadata`: top-level
    /// keys merge and an explicit null deletes one. The strike release
    /// writes the car's own metadata through it (`strike_release`).
    pub(crate) async fn patch_job_metadata(&self, job_id: &str, body: Value) -> Result<()> {
        self.call(
            reqwest::Method::PATCH,
            &format!("/api/jobs/{job_id}/metadata"),
            Some(body),
        )
        .await
        .map(|_| ())
    }

    async fn put_step(&self, job_id: &str, step_id: &str, body: Value) -> Result<()> {
        self.call(
            reqwest::Method::PUT,
            &format!("/api/jobs/{job_id}/steps/{step_id}"),
            Some(body),
        )
        .await
        .map(|_| ())
    }

    /// Complete a step carrying `writes`, as TWO writes: the writes to
    /// the merge door, then the status alone through the PUT.
    ///
    /// WHY TWO (backlog e39a9d2a, stage 2 of design 93d2bddb). This was
    /// one PUT of `{status, metadata}`, the metadata a read-merge-write
    /// of the step as the packet was read. That is correct under the
    /// live rule (the PUT refuses only a body that OMITS a stored key),
    /// but David's decided end state refuses ANY metadata body on the
    /// PUT, and a read-merge-write can still race: a key a concurrent
    /// writer adds between the read and the PUT is refused (stage 1)
    /// rather than kept. The merge door is one transaction against the
    /// row as it stands, so it cannot race, and it is the only form
    /// that survives the tighten.
    ///
    /// MERGE FIRST: required-at-done fields are validated when the step
    /// flips to completed, so the evidence must already be on the row.
    /// The cost is a window where the fields are written and the step
    /// is still open; if the completion is then refused at done, the
    /// step stays open carrying the writes, and a retry re-merges them
    /// — each verb judges the row's contract BEFORE the first write
    /// ([`contract_check`]), so the refusal it can see is not sent.
    /// An empty `writes` sends no merge at all.
    ///
    /// `step` is the step as the verb read it: a step holding a resource
    /// claim exits only on a status PUT naming that claim (backlog
    /// 7b5195ea, [`boss_jobs::flow_resources::exiting`]).
    async fn complete_step(
        &self,
        job_id: &str,
        step: &Value,
        writes: &Map<String, Value>,
    ) -> Result<()> {
        let packet = self.packet(job_id).await?;
        recovery_hold_check(&packet, writes, (self.hold_now)())?;
        let step_id = step_id(step)?;
        if !writes.is_empty() {
            self.patch_step_metadata(job_id, step_id, Value::Object(writes.clone()))
                .await?;
        }
        let body = boss_jobs::flow_resources::exiting(step, completed_status());
        self.put_step(job_id, step_id, body).await
    }
}

/// Ordinary routes to real work may end a hold through its machine's
/// recorded lifecycle. A stale/closing completion cannot use recovery
/// itself as proof that the declared relapse window elapsed (85940e9c).
fn recovery_hold_check(
    packet: &Value,
    writes: &Map<String, Value>,
    now: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<()> {
    if boss_jobs::recovery_hold::real_work_disposition(writes.get("disposition")) {
        return Ok(());
    }
    let metadata = packet.get("metadata").context(
        "recovery hold cannot be judged: the packet metadata field was not observed; \
         no completion evidence or status was written. An unread window is not expiry.",
    )?;
    let retained_mark = if metadata
        .get(crate::trust_boundary::KEY)
        .is_some_and(|value| !value.is_null())
    {
        " The observed packet still carried trust_boundary; this refusal did not clear it."
    } else {
        ""
    };
    match boss_jobs::recovery_hold::state(metadata, now) {
        boss_jobs::recovery_hold::State::NotHeld | boss_jobs::recovery_hold::State::Elapsed => {
            Ok(())
        }
        boss_jobs::recovery_hold::State::Waiting { until } => bail!(
            "recovery hold is still running until {}: recovery is not expiry; no completion \
             evidence or status was written. Leave the machine-owned recovery watch open.{retained_mark}",
            until.to_rfc3339()
        ),
        boss_jobs::recovery_hold::State::Unknown(why) => bail!(
            "recovery hold cannot be judged: {why}; no completion evidence or status was \
             written. An unread window is not expiry.{retained_mark}"
        ),
    }
}

fn step_id(step: &Value) -> Result<&str> {
    step.get("id")
        .and_then(Value::as_str)
        .context("the step carries no id")
}

fn title_of(packet: &Value) -> &str {
    crate::envelope::job_title(packet).unwrap_or("?")
}

/// The step as the packet holds it after the write, by id.
fn step_after<'a>(packet: &'a Value, id: &str) -> Result<&'a Value> {
    crate::envelope::steps(packet)
        .into_iter()
        .find(|s| s.get("id").and_then(Value::as_str) == Some(id))
        .with_context(|| format!("the packet read back without step {id}"))
}

/// A 204 is a claim; the read-back is the fact. The step must be
/// completed and hold every key that was sent, or this fails naming
/// what it holds instead (`job::confirm_patch`'s report).
fn confirm_completed(step: &Value, writes: &Map<String, Value>) -> Result<()> {
    let now = step.get("metadata").cloned().unwrap_or_else(|| json!({}));
    let (report, all_took) = crate::job::confirm_patch(&now, &Value::Object(writes.clone()));
    if status_of(step) != "completed" {
        bail!(
            "the API answered the PUT but the step reads back as {} — not completed\n{report}",
            status_of(step)
        );
    }
    if !all_took {
        bail!(
            "the API answered the PUT but the step does not hold what was sent — a silent \
             no-op\n{report}"
        );
    }
    Ok(())
}

/// The warning a self-closing alarm earns when a human triages it.
///
/// WHY (backlog 2228dea3, measured 2026-09-22). An estate alarm closes
/// ITSELF: `estate.recover` watches the comparison series and, when the
/// finding stops appearing, completes the alarm's TRIAGE step with
/// disposition `stale`. Two `disk_tight:w-1` alarms closed that way on
/// 2026-09-18.
///
/// A third did not, and the reason was a race nobody could see:
///
/// ```text
///   14114f92  triage completed by automation:rule:estate-recover-on-comparison -> stale
///   e1fea3b2  triage completed by agent-claude                                 -> build
/// ```
///
/// Same finding, same scope, same host. Triaging it to `build` took the
/// step the recovery acts on, so when the condition cleared — 0 of 20
/// consecutive comparisons still carrying it — the recovery had nothing
/// to complete, the withdrawal terminals were already skipped, and an
/// urgent alarm sat open on the queue with its condition long gone.
///
/// NOTHING SAID SO, BEFORE OR AFTER, and that is the whole defect. An
/// estate alarm is a `backlog-item`: it sits in the backlog station,
/// `boss orient` lists it among the rest, and it has a `triage` step
/// like everything else. Triaging it looks exactly like ordinary queue
/// work, and doing it silently disables a mechanism that would have
/// closed the packet for free.
///
/// THE PREDICATE IS THE HANDLER'S OWN. `estate_recover::finding_of`
/// reads `metadata.estate_finding` and matches on it; so does this. Not
/// a guess about titles or kinds — the same key, so the warning cannot
/// disagree with the thing it is warning about (§9a).
///
/// A WARNING, NOT A REFUSAL. An operator may genuinely want to route an
/// alarm — one that will not clear on its own needs a human disposition
/// — and refusing that would leave no way to act on it at all.
pub(crate) fn self_closing_warning(packet: &Value, disposition: &str) -> Option<String> {
    let finding = packet
        .get("metadata")
        .and_then(|m| m.get("estate_finding"))
        .and_then(Value::as_str)?;
    if disposition == "stale" {
        // The disposition the recovery itself uses. Taking the step to
        // reach the same terminal is not taking anything over.
        return None;
    }
    Some(format!(
        "boss triage: WARNING — this packet is a self-closing estate alarm          (`{finding}`). `estate.recover` closes one by completing THIS step with          disposition `stale` once the finding stops appearing in the comparison series.          Triaging it `{disposition}` takes that over: the withdrawal terminals skip, and          if the condition clears later the recovery will have nothing to complete and the          alarm stays open with its cause long gone (measured on e1fea3b2, backlog          2228dea3). If the finding is live and needs a person, this is right; if you are          routing it because it appeared in the queue, let it close itself."
    ))
}

#[derive(Default)]
struct TriageLabels<'a> {
    mark: Option<&'a crate::trust_boundary::Mark>,
    company_outcome: Option<&'a str>,
}

async fn triage(
    wire: &Wire,
    item: &str,
    disposition: &str,
    evidence: &str,
    of: Option<&str>,
    labels: TriageLabels<'_>,
) -> Result<()> {
    triage_with(
        wire,
        item,
        disposition,
        evidence,
        of,
        labels,
        crate::trust_boundary::read_areas_for_the_verb,
    )
    .await
}

/// [`triage`], with the reader of the trust-area list handed in — the
/// verb's is [`crate::trust_boundary::read_areas_for_the_verb`], and a
/// test's is a list or a failure it chose.
async fn triage_with(
    wire: &Wire,
    item: &str,
    disposition: &str,
    evidence: &str,
    of: Option<&str>,
    labels: TriageLabels<'_>,
    read_areas: impl FnOnce() -> Result<Vec<crate::trust_boundary::Area>>,
) -> Result<()> {
    let packet = wire.resolve(item, None).await?;
    let step = open_step(&packet, "triage").map_err(|e| anyhow!("{e}"))?;
    let TriageLabels {
        mark,
        company_outcome,
    } = labels;
    if let Some(slug) = company_outcome {
        if packet.get("kind").and_then(Value::as_str) != Some("backlog-item") {
            bail!("{}: --company-outcome is for backlog items", short(&packet));
        }
        crate::company_outcomes::validate_slug(slug)?;
    }
    // The original a duplicate names is RESOLVED, not copied: the
    // record carries the full id of a packet that exists, read back,
    // never the eight characters that were typed.
    let original = match of {
        Some(given) => Some(wire.resolve(given, None).await.with_context(|| {
            format!("--of {given}: the original a duplicate names must be a packet")
        })?),
        None => None,
    };
    let original_id = original
        .as_ref()
        .map(|o| crate::envelope::job_id(o).context("the original has no id"))
        .transpose()?;
    if let Some(w) = self_closing_warning(&packet, disposition) {
        eprintln!("{w}");
    }
    let writes = triage_writes(step, disposition, evidence, original_id)
        .map_err(|e| anyhow!("{}: {e}", short(&packet)))?;
    recovery_hold_check(&packet, &writes, (wire.hold_now)())?;
    let jid = crate::envelope::job_id(&packet).context("the packet has no id")?;
    let sid = step_id(step)?;
    // THE OFFER'S LIST BEFORE THE ROUTE (backlog a693cf9d): a route that
    // opens a build, on an item nobody marked, names the trust areas —
    // and the list is read HERE, before any write, because a list that
    // could not be read used to cost one stderr line after the item had
    // already been routed unmarked. A refusal leaves the step open.
    let offer = if mark.is_none()
        && matches!(disposition, "build" | "design")
        && crate::trust_boundary::declared(&packet).is_none()
    {
        Some(read_areas().with_context(|| {
            format!(
                "{}: a `{disposition}` route on an unmarked item offers the trust areas, and \
                 {} could not be read — nothing was written; the triage step is still open",
                short(&packet),
                crate::trust_boundary::REGISTRY
            )
        })?)
    } else {
        None
    };
    // The labels go on the packet before triage opens the route. Dispatch
    // needs the trust mark (486dde37) and the outcome (106a015f) at claim time.
    let mut job_writes = Map::new();
    if let Some(m) = mark {
        job_writes.insert(crate::trust_boundary::KEY.into(), m.value());
    }
    if let Some(slug) = company_outcome {
        job_writes.insert(boss_jobs::COMPANY_OUTCOME_KEY.into(), json!(slug));
    }
    if !job_writes.is_empty() {
        wire.patch_job_metadata(jid, Value::Object(job_writes))
            .await
            .context("writing triage labels onto the packet")?;
    }
    if let Some(slug) = company_outcome {
        let tagged = wire.packet(jid).await.context(
            "the metadata door answered, but the classification could not be read back; the triage completion was not sent",
        )?;
        if tagged["metadata"][boss_jobs::COMPANY_OUTCOME_KEY] != slug {
            bail!(
                "{}: the metadata door answered, but company_outcome reads back as {} instead of {slug}; the triage completion was not sent",
                short(&packet),
                tagged["metadata"][boss_jobs::COMPANY_OUTCOME_KEY]
            );
        }
    }
    let completion = wire.complete_step(jid, step, &writes).await;
    if let Some(slug) = company_outcome {
        completion.with_context(|| {
            format!(
                "completing the triage step after company_outcome={slug} was written and read back"
            )
        })?;
    } else {
        completion?;
    }

    let after = wire.packet(jid).await?;
    confirm_completed(step_after(&after, sid)?, &writes)?;
    if let Some(slug) = company_outcome
        && after["metadata"][boss_jobs::COMPANY_OUTCOME_KEY] != slug
    {
        bail!(
            "{}: triage completed, but company_outcome reads back as {} instead of {slug}",
            short(&packet),
            after["metadata"][boss_jobs::COMPANY_OUTCOME_KEY]
        );
    }
    if let Some(m) = mark
        && crate::trust_boundary::declared(&after).as_ref() != Some(m)
    {
        bail!(
            "{}: triage completed, but the packet does not hold the trust-boundary mark that \
             was sent ({}) — re-mark it with `boss mark` before it is dispatched",
            short(&packet),
            m.value()
        );
    }
    // THE OFFER: a route that opens a build, on an item nobody marked,
    // names the areas — the triager is the one who measured the change.
    // The list was read above, before the first write.
    if let Some(areas) = &offer
        && crate::trust_boundary::declared(&after).is_none()
    {
        eprintln!("{}", crate::trust_boundary::offer(areas, jid));
    }
    println!(
        "boss triage: {} \"{}\" — triage completed: {disposition}{}{}{}\n  {}",
        short(&packet),
        title_of(&packet),
        original
            .as_ref()
            .map(|o| format!(" of {} \"{}\"", short(o), title_of(o)))
            .unwrap_or_default(),
        mark.and_then(|m| m.area.as_deref())
            .map(|a| format!(", marked trust-boundary ({a}) — its car is gated held"))
            .unwrap_or_default(),
        company_outcome
            .map(|slug| format!(", company outcome {slug}"))
            .unwrap_or_default(),
        standing(&after)
    );
    Ok(())
}

/// `boss mark`: the trust-boundary mark on an item already triaged
/// (backlog b9352041). Judged against the list before anything is read,
/// written through the job's merge door — never a step — and read back:
/// a 2xx the packet does not reflect is a failure. An item already
/// marked in that area is left alone ([`crate::trust_boundary::plan`]).
pub(crate) async fn mark_trust_boundary(
    wire: &Wire,
    item: &str,
    areas: &[crate::trust_boundary::Area],
    area: &str,
    reason: &str,
) -> Result<()> {
    use crate::trust_boundary::{KEY, Plan, declared, mark, plan};
    let want = mark(areas, area, reason).map_err(|e| anyhow!("{e}"))?;
    let packet = wire.resolve(item, None).await?;
    let jid = crate::envelope::job_id(&packet).context("the packet has no id")?;
    let area = want.area.as_deref().unwrap_or("?");
    let was = match plan(&packet, &want) {
        Plan::Already(have) => {
            println!(
                "boss mark: {} \"{}\" — already marked trust-boundary ({area}): {}; nothing \
                 written. Its car is gated held.",
                short(&packet),
                title_of(&packet),
                have.reason.as_deref().unwrap_or("(no reason recorded)")
            );
            return Ok(());
        }
        Plan::Write(was) => was,
    };
    wire.patch_job_metadata(jid, json!({ KEY: want.value() }))
        .await
        .context("writing the trust-boundary mark onto the packet")?;
    let after = wire.packet(jid).await?;
    if declared(&after).as_ref() != Some(&want) {
        bail!(
            "{}: the API answered the write, but the packet does not hold the trust-boundary \
             mark that was sent ({}) — it reads {}",
            short(&packet),
            want.value(),
            after
                .get("metadata")
                .and_then(|m| m.get(KEY))
                .cloned()
                .unwrap_or(Value::Null)
        );
    }
    println!(
        "boss mark: {} \"{}\" — marked trust-boundary ({area}){}; its car is gated held\n  {}",
        short(&packet),
        title_of(&packet),
        was.map(|m| format!(
            ", replacing the mark in area {}",
            m.area.as_deref().unwrap_or("(none recorded)")
        ))
        .unwrap_or_default(),
        standing(&after)
    );
    Ok(())
}

pub(crate) async fn fold(
    wire: &Wire,
    design: &str,
    change: &str,
    folded_into: Option<&str>,
) -> Result<()> {
    let packet = wire.resolve(design, Some("design-doc")).await?;
    let step = foldable(&packet).map_err(|e| anyhow!("{e}"))?;
    let writes =
        fold_writes(step, change, folded_into).map_err(|e| anyhow!("{}: {e}", short(&packet)))?;
    let jid = crate::envelope::job_id(&packet).context("the packet has no id")?;
    let sid = step_id(step)?;
    wire.complete_step(jid, step, &writes).await?;

    let after = wire.packet(jid).await?;
    confirm_completed(step_after(&after, sid)?, &writes)?;
    println!(
        "boss fold: {} \"{}\" — fold completed; {}",
        short(&packet),
        title_of(&packet),
        standing(&after)
    );
    Ok(())
}

/// `Some(reason)` holds, `None` releases — one path, because both are
/// the same one-key write to the review step's merge door (the key set,
/// or nulled to delete it), and the read-back checks the key the same
/// way the readers do (`stranded::marked`). The verb goes through
/// [`hold_reserved`] since `--releaser` (backlog 0cfc57e6), so this
/// shorthand is the tests' alone.
#[cfg(test)]
pub(crate) async fn hold(wire: &Wire, car: &str, reason: Option<&str>) -> Result<()> {
    hold_inner(wire, car, reason, None, &Releaser::default(), |_| {
        Ok("1".repeat(40))
    })
    .await
}

/// `hold`, given from the shell `releaser` describes: a bare release
/// by the car's builder run is refused before the write, the same
/// refusal the review release makes (`review_verdict::may_release`,
/// backlog b7b02024 car 3), and a bare release records what it lifted,
/// who signed it, the run if one is exported, and whether the shell was
/// an agent's, under
/// `review_verdict::BARE_RELEASE` (review 5aa91689 N2). Placing a hold
/// is open; transferring an existing reservation is its owner's act.
pub(crate) async fn hold_as(
    wire: &Wire,
    car: &str,
    reason: Option<&str>,
    releaser: &Releaser,
) -> Result<()> {
    hold_inner(
        wire,
        car,
        reason,
        None,
        releaser,
        crate::review_verdict::forge_sha,
    )
    .await
}

/// `boss hold <car> --reason <r> [--releaser <actor>]`: the hold, and
/// when `reserved_for` names an actor, `releaser` beside it in the same
/// merge ([`boss_jobs::car::RELEASER`], design 393bdef6 Q1): the release
/// rule is refused on this car and it waits for a person.
pub(crate) async fn hold_reserved(
    wire: &Wire,
    car: &str,
    reason: &str,
    reserved_for: Option<&str>,
) -> Result<()> {
    hold_inner(
        wire,
        car,
        Some(reason),
        reserved_for,
        &Releaser::default(),
        crate::review_verdict::forge_sha,
    )
    .await
}

/// May the wire's caller, in the shell `releaser` describes, lift
/// `packet`'s hold with no review? The bare release's refusals, in its
/// order: a pinned FORMAL executor requirement, the car's own builder
/// run (`review_verdict::may_release`), and a release reserved for
/// someone else (`car_release::may_release_as`). `Ok` is the actor the
/// release is signed as. ONE DOOR FOR EVERY BARE LIFT: `boss release`
/// asks it, and so does the strike release before it lifts the red-train
/// hold its strike placed (backlog 79129752), so the two cannot disagree
/// about who may take a hold off.
pub(crate) async fn may_lift_bare<'w>(
    wire: &'w Wire,
    packet: &Value,
    releaser: &Releaser,
) -> Result<&'w str> {
    if crate::review_verdict::pinned_executor_requirement(wire, packet).await?
        == boss_jobs::executor_attestation::ExecutorProvenanceRequirement::Verified
    {
        bail!(
            "boss release: the pinned FORMAL executor requirement needs an authenticated reviewer receipt; a bare release cannot erase it"
        );
    }
    crate::review_verdict::may_release(packet, releaser.run()).map_err(|why| anyhow!("{why}"))?;
    let by = wire
        .caller_id()
        .context("an unnamed release is refused before it is sent")?;
    boss_jobs::car_release::may_release_as(wire, packet, by)
        .await
        .map_err(|why| anyhow!("{why}"))?;
    Ok(by)
}

/// After a strike release cleared `car`'s strikes (`car` is the read-back
/// of that write), lift the red-train hold its strike placed on the
/// review step, through that step's merge door, and say in one line what
/// became of the step's hold (backlog 79129752). The decision is
/// `boss_jobs::car::hold_lifted_by_strike_release`'s, the authority
/// [`may_lift_bare`]'s; a hold either keeps stays where it is, and the
/// line says why, because "it boards at the next tick" over a live hold
/// is the silence car 775feba5 sat in. The lift records what it lifted
/// under `review_verdict::BARE_RELEASE`, marked as the strike release's.
pub(crate) async fn lift_struck_hold(
    wire: &Wire,
    car: &Value,
    cleared_trains: &[String],
    releaser: &Releaser,
) -> Result<String> {
    let boards = "it boards at the next tick";
    let Ok(review) = holdable(car) else {
        return Ok(boards.into());
    };
    let review_md = review.get("metadata").unwrap_or(&Value::Null);
    let Some(held) = boss_jobs::stranded::marked(review_md, "hold") else {
        return Ok(boards.into());
    };
    let remaining = crate::strike_release::red_trains(car);
    let Some(mut body) =
        boss_jobs::car::hold_lifted_by_strike_release(review_md, cleared_trains, remaining)
    else {
        return Ok(format!(
            "its review step still holds it, and that hold is not this look's to lift: {held}"
        ));
    };
    let by = match may_lift_bare(wire, car, releaser).await {
        Ok(by) => by,
        Err(why) => {
            return Ok(format!(
                "its review step's red-train hold stays, as a bare release would leave it: {why}"
            ));
        }
    };
    let jid = crate::envelope::job_id(car).context("the car has no id")?;
    let sid = step_id(review)?;
    // THE CAR READ AGAIN AFTER THE AUTHORITY AWAIT (review 5d605949 R1).
    // This read is NOT what keeps a hold written meanwhile: the write
    // below is, judged under the row's lock on the raw keys every
    // hold-clearing write is fenced on (backlog df57ede3; until then
    // this re-read only narrowed the window to one round trip). It stays
    // for the one thing the decider reads that the fence cannot compare:
    // a strike is the CAR's metadata, not the review step's. Asking the
    // whole decider again also answers a step that already moved with a
    // line, before a write the door would refuse.
    let fresh = wire.packet(jid).await?;
    let standing = step_after(&fresh, sid)?
        .get("metadata")
        .unwrap_or(&Value::Null);
    let strikes = crate::strike_release::red_trains(&fresh);
    if boss_jobs::car::hold_lifted_by_strike_release(standing, cleared_trains, strikes).is_none() {
        return Ok(format!(
            "the car changed while this look judged it ({strikes} red-train strike(s) now), so \
             the lift is not sent and {}",
            hold_that_stands(standing, &held)
        ));
    }
    let at = crate::sor_client::stamp(boss_clock_client::wall_now());
    let mut record = crate::review_verdict::bare_release_record(&held, by, &at, releaser);
    record["strike_release"] = json!(true);
    body[crate::review_verdict::BARE_RELEASE] = record;
    let lifted = crate::car_retire::patch_step_metadata_expecting(
        wire,
        jid,
        sid,
        body,
        &boss_jobs::car_release::release_write_expectation(car),
    )
    .await
    .context(
        "the strikes are cleared, but the lift of the review step's red-train hold was not \
         answered as written",
    )?;
    let after = wire.packet(jid).await?;
    let now = step_after(&after, sid)?
        .get("metadata")
        .unwrap_or(&Value::Null);
    if lifted == crate::car_retire::Judged::Moved {
        return Ok(format!(
            "its review step's hold moved before the lift landed, so the lift was refused (409 {}) \
             and {}",
            boss_jobs::step_metadata_write::STEP_CHANGED_CODE,
            hold_that_stands(now, &held)
        ));
    }
    if let Some(still) = boss_jobs::stranded::marked(now, "hold") {
        bail!(
            "the strikes are cleared, and the API answered the hold's lift, but the review step \
             still reads as held: {still:?}"
        );
    }
    Ok(format!(
        "the red-train hold its strike placed is lifted with it (was: {held}); {boards}"
    ))
}

/// What a lift that did not land left on the review step, beside the hold
/// it had judged.
fn hold_that_stands(review_md: &Value, judged: &str) -> String {
    let now = boss_jobs::stranded::marked(review_md, "hold");
    let at = review_md
        .get(boss_jobs::car::HOLD_SHA)
        .and_then(Value::as_str)
        .map(|sha| format!(" at {sha}"))
        .unwrap_or_default();
    format!(
        "the review step keeps what it reads now: {}{at} (the hold judged was: {judged})",
        now.as_deref().unwrap_or("no hold")
    )
}

async fn hold_inner<F>(
    wire: &Wire,
    car: &str,
    reason: Option<&str>,
    reserved_for: Option<&str>,
    releaser: &Releaser,
    mut forge: F,
) -> Result<()>
where
    F: FnMut(&str) -> Result<String>,
{
    if let Some(r) = reserved_for
        && r.trim().is_empty()
    {
        bail!(
            "--releaser is blank — it names the actor id the car's release is reserved for; \
             leave it out to reserve the release for no one"
        );
    }
    if let Some(r) = reason
        && r.trim().is_empty()
    {
        bail!(
            "--reason is blank — the yard shows the reason beside the held car, and a bare \
             hold reads 'no reason recorded' to every operator after you"
        );
    }
    let packet = wire.car(car).await?;
    if reason.is_some() {
        wire.refuse_collected_car(&packet, "boss hold").await?;
    }
    let review = holdable(&packet).map_err(|e| anyhow!("{e}"))?;
    let branch = packet
        .pointer("/metadata/branch")
        .and_then(Value::as_str)
        .unwrap_or("?");
    let review_md = review.get("metadata").unwrap_or(&Value::Null);
    let already = boss_jobs::stranded::marked(review_md, "hold");
    let patch = match reason {
        Some(r) => {
            let mut body = hold_patch(review_md, r);
            if let Some(who) = reserved_for {
                if already.is_some()
                    && review_md
                        .get(boss_jobs::car::RELEASER)
                        .is_some_and(|current| current != &json!(who.trim()))
                {
                    let by = wire
                        .caller_id()
                        .context("an unnamed reservation transfer is refused before it is sent")?;
                    boss_jobs::car_release::may_release_as(wire, &packet, by)
                        .await
                        .map_err(|why| anyhow!("{why}"))?;
                }
                body[boss_jobs::car::RELEASER] = json!(who.trim());
            }
            body
        }
        None => {
            if already.is_none() {
                // A car the conductor holds after red trains carries no
                // review marker, so "no hold" was the answer this verb
                // gave it — true of the step, false of the car (backlog
                // c96aac11). Its door is named instead.
                let reds = crate::strike_release::red_trains(&packet);
                if reds > 0 {
                    bail!(
                        "boss release: {} {branch} \"{}\" carries no review hold, but it carries \
                         {reds} red-train strike(s) — the conductor holds a car at the policy's \
                         max_red_trains until someone looks. Record the look: `boss release \
                         {branch} --diagnosis-file <PATH>`, a diagnosis naming a failed train's \
                         gate-run it rode by full id (RED gate, or checked GREEN gate with \
                         completed failing Forge CI).",
                        short(&packet),
                        title_of(&packet)
                    );
                }
                println!(
                    "boss release: {} {branch} \"{}\" carries no hold — nothing to release",
                    short(&packet),
                    title_of(&packet)
                );
                return Ok(());
            }
            let by = may_lift_bare(wire, &packet, releaser).await?;
            let at = crate::sor_client::stamp(boss_clock_client::wall_now());
            let mut body = release_patch_body();
            body[crate::review_verdict::BARE_RELEASE] = crate::review_verdict::bare_release_record(
                already.as_deref().unwrap_or_default(),
                by,
                &at,
                releaser,
            );
            body
        }
    };
    // A STOP preserves a live review obligation but is not itself reviewable
    // (8bd1bcf5, A2156). The independent marker survives same-text re-holds.
    // Reading the forge only supplies observational evidence; darkness,
    // movement or malformed output cannot take away the brake.
    let mut patch = patch;
    let inherited_head = if patch.get(boss_jobs::car::HOLD_SHA) == Some(&Value::Null) {
        None
    } else {
        boss_jobs::car_release::hold_sha(&packet).map(str::to_owned)
    };
    let jid = crate::envelope::job_id(&packet).context("the car has no id")?;
    let sid = step_id(review)?;
    let observed_head = if let Some(reason) = reason {
        patch[boss_jobs::car::OPERATOR_STOP] = json!(true);
        patch["hold_placed_at_head"] = Value::Null;
        // Persist and verify the brake BEFORE optional network observation.
        // A hanging forge cannot leave a boardable car behind it.
        wire.patch_step_metadata(jid, sid, patch).await?;
        let stopped = wire.packet(jid).await?;
        let stopped_md = step_after(&stopped, sid)?
            .get("metadata")
            .unwrap_or(&Value::Null);
        if boss_jobs::stranded::marked(stopped_md, "hold").as_deref() != Some(reason.trim())
            || boss_jobs::car_release::hold_sha(&stopped) != inherited_head.as_deref()
            || stopped_md.get(boss_jobs::car::OPERATOR_STOP) != Some(&json!(true))
        {
            bail!("the operator STOP or its inherited review binding did not read back");
        }
        let read = (|| -> Result<String> {
            if branch == "?" || branch.trim().is_empty() {
                bail!("the car records no branch");
            }
            let reference = format!("refs/heads/{branch}");
            let head = forge(&reference)?;
            if head.len() != 40 || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
                bail!("the forge returned a malformed head");
            }
            if forge(&reference)? != head {
                bail!("the forge head moved during the observation");
            }
            Ok(head)
        })();
        match read {
            Ok(head) => {
                wire.patch_step_metadata(jid, sid, json!({"hold_placed_at_head":head}))
                    .await
                    .context(
                        "the STOP is written; cannot retain its optional forge-head evidence",
                    )?;
                Some(head)
            }
            Err(why) => {
                eprintln!(
                    "boss hold: placing STOP unbound; forge-head evidence unavailable: {why:#}"
                );
                None
            }
        }
    } else {
        wire.patch_step_metadata(jid, sid, patch).await?;
        None
    };

    let after = wire.packet(jid).await?;
    if reason.is_some() {
        if boss_jobs::car_release::hold_sha(&after) != inherited_head.as_deref() {
            bail!("the STOP was written but its inherited review binding changed");
        }
        let got = step_after(&after, sid)?
            .pointer("/metadata/hold_placed_at_head")
            .and_then(Value::as_str);
        if got != observed_head.as_deref() {
            bail!("the STOP was written but its forge-head evidence did not read back");
        }
    }
    let now = boss_jobs::stranded::marked(
        step_after(&after, sid)?
            .get("metadata")
            .unwrap_or(&Value::Null),
        "hold",
    );
    if let Some(who) = reserved_for.map(str::trim) {
        let read = boss_jobs::car_release::reserved_for(&after);
        if read != Some(who) {
            bail!(
                "the API answered the write but the review step reads back releaser {read:?}, \
                 not {who:?} — the reservation did not take"
            );
        }
    }
    if reason.is_some() {
        wire.refuse_collected_car(&after, "boss hold")
            .await
            .context(
            "the hold was written; cannot confirm dock protection from the post-write train census",
            )?;
    }
    match (reason, now) {
        (Some(r), Some(held)) if held == r.trim() => println!(
            "boss hold: {} {branch} \"{}\" — held: {held}\n  it stays at the dock and does not \
             board until `boss release {branch}`",
            short(&packet),
            title_of(&packet)
        ),
        (Some(_), held) => bail!(
            "the API answered the write but the review step reads back {} — the hold did not take",
            held.map(|h| format!("holding {h:?}"))
                .unwrap_or_else(|| "with no hold".into())
        ),
        (None, None) => println!(
            "boss release: {} {branch} \"{}\" — released (was: {})\n  {}",
            short(&packet),
            title_of(&packet),
            already.unwrap_or_default(),
            bare_release_note(review)
        ),
        (None, Some(held)) => {
            bail!("the API answered the write but the review step still reads as held: {held:?}")
        }
    }
    if let Some(who) = reserved_for.map(str::trim) {
        println!(
            "  its release is reserved for {who} (releaser): the release rule leaves it to a person"
        );
    }
    Ok(())
}

// ----------------------------------------------------------------------
// `boss step complete` — the generic completion.
//
// WHY (backlog d7d28a54). The five verbs above cover five step kinds.
// Every other completion is a hand-built `boss-api PUT
// /api/jobs/{id}/steps/{sid}` whose body must be read off the packet
// first, and the page march is about to ask for ~94 of them (47 routes
// x `measure` + `file`). The three hazards that PUT carries are all in
// `boss-jobs/src/http/steps.rs`: `metadata` is REPLACED wholesale by
// the body's top-level keys, so a naive completion would delete the
// step's `procedure` and its `agent` block — since e39a9d2a the PUT
// refuses such a body (409, naming the dropped keys), and the decided
// end state refuses ANY metadata body, so the fields go through the
// step merge door and the PUT carries the status alone
// (`Wire::complete_step`);
// an UNKNOWN field name is not refused but
// stored beside the real ones, so a name typed from memory reads as
// success and records nothing (retro 27fad542, class B); and a 204 is
// a claim, not a fact.
// ----------------------------------------------------------------------

/// A field the caller supplied, with its value already off the shell —
/// from `--field name=value` or read from `--field-file name=PATH`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Given {
    pub name: String,
    pub value: String,
}

/// `name=rest`, split on the FIRST `=`: a value carries `=` of its own
/// (a branch, a query, a probe line), and a name never does.
pub(crate) fn parse_pair(flag: &str, raw: &str) -> Result<(String, String), String> {
    match raw.split_once('=') {
        Some((name, value)) if !name.trim().is_empty() => {
            Ok((name.trim().to_string(), value.to_string()))
        }
        _ => Err(format!(
            "{flag} takes `name=value` (everything after the first `=` is the value) — got {raw:?}"
        )),
    }
}

/// The two flags read into one ordered list. The shell is removed here
/// and nowhere else: an argv value is trimmed, a file's bytes lose only
/// the editor's final newline.
pub(crate) fn given_values(fields: &[String], files: &[String]) -> Result<Vec<Given>> {
    let mut out = Vec::new();
    for raw in fields {
        let (name, value) = parse_pair("--field", raw).map_err(|e| anyhow!("{e}"))?;
        let value = value.trim().to_string();
        if value.is_empty() {
            // The one artifact of the 2376b89e defect that is
            // unambiguous, refused the way `prose::text_or_file`
            // refuses it and naming this flag's own file door.
            bail!(
                "--field {name}= is empty — nothing would be recorded. If a command \
                 substitution ate it, quote the value with SINGLE quotes or pass it through \
                 `--field-file {name}=<PATH>`: backticks inside double quotes are run by the \
                 shell before this verb sees them."
            );
        }
        out.push(Given { name, value });
    }
    for raw in files {
        let (name, path) = parse_pair("--field-file", raw).map_err(|e| anyhow!("{e}"))?;
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("--field-file {name}={path}: reading it"))?;
        let value = text.trim_end().to_string();
        if value.trim().is_empty() {
            bail!("--field-file {name}={path} is empty — nothing would be recorded");
        }
        out.push(Given { name, value });
    }
    Ok(out)
}

/// The row's contract, rendered for a refusal: what it declares, with
/// each field's type and whether it is required.
pub(crate) fn declares(fields: &[Field]) -> String {
    if fields.is_empty() {
        return "nothing".to_string();
    }
    fields
        .iter()
        .map(|f| {
            format!(
                "{} ({}{})",
                f.name,
                if f.required { "required " } else { "" },
                f.field_type
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// One value, typed by what the ROW declares rather than by what argv
/// carries. Everything reaching a verb through argv is a string; a
/// `number` field given `"3"` would be stored as a string and refused
/// at done by `validate_field_type`, one round trip later and in the
/// API's words rather than this flag's.
pub(crate) fn coerce(field: &Field, raw: &str) -> Result<Value, String> {
    let wrong = |want: &str| {
        format!(
            "`{}` is declared `{}` — {raw:?} is not {want}",
            field.name, field.field_type
        )
    };
    if let Some(allowed) = enum_values(&field.field_type) {
        return if allowed.contains(&raw) {
            Ok(json!(raw))
        } else {
            Err(format!(
                "`{raw}` is not a value `{}` declares — one of [{}]",
                field.name,
                allowed.join(", ")
            ))
        };
    }
    match field.field_type.as_str() {
        "number" => raw
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
            .map(|n| json!(n))
            .ok_or_else(|| wrong("a number")),
        "integer" => raw
            .parse::<i64>()
            .map(|n| json!(n))
            .map_err(|_| wrong("an integer")),
        "boolean" => match raw {
            "true" => Ok(json!(true)),
            "false" => Ok(json!(false)),
            _ => Err(wrong("`true` or `false`")),
        },
        // A structured field's value is JSON, and JSON on a command
        // line is quoting the shell will fight: the refusal names the
        // file door, which is where a questions array belongs anyway.
        kind @ ("array" | "object") => {
            let value: Value = serde_json::from_str(raw).map_err(|e| {
                format!(
                    "`{}` is declared `{kind}` and its value must be JSON — {e}. JSON through \
                     argv is a quoting fight: write it to a file and pass `--field-file {}=<PATH>`",
                    field.name, field.name
                )
            })?;
            let ok = if kind == "array" {
                value.is_array()
            } else {
                value.is_object()
            };
            if ok {
                Ok(value)
            } else {
                Err(wrong(&format!("a JSON {kind}")))
            }
        }
        // string / uri / date / date-time, and any type spec this
        // version does not know: the text as given. The registry's own
        // validator below judges it, so an unknown spec is not guessed
        // at here.
        _ => Ok(json!(raw)),
    }
}

/// What the completion writes, decided against the step's declared
/// fields with the step KIND's fields folded in — what the API actually
/// judges against. THE UNDECLARED KEY IS THE HAZARD: `update_step`
/// merges the body over the step and stores a name no field declares,
/// so a typo answers 204 and records an annotation nobody reads.
/// Refused here, by name, naming what the row does declare.
pub(crate) fn field_writes_against(
    step: &Value,
    given: &[Given],
    kind_fields: Vec<Field>,
) -> Result<Map<String, Value>, String> {
    let declared = with_kind_fields(declared_fields(step), kind_fields);
    let mut writes = Map::new();
    for g in given {
        let field = declared.iter().find(|f| f.name == g.name).ok_or_else(|| {
            format!(
                "this step's row declares no `{}` field — it declares: {}. The API would not \
                 refuse it: an undeclared key is STORED beside the real ones and answers 204, \
                 so a name typed from memory reads as success and records nothing (retro \
                 27fad542)",
                g.name,
                declares(&declared)
            )
        })?;
        if writes.contains_key(&g.name) {
            return Err(format!(
                "`{}` was given twice — one value would silently win",
                g.name
            ));
        }
        writes.insert(g.name.clone(), coerce(field, &g.value)?);
    }
    Ok(writes)
}

/// The completion judged by the SERVER'S OWN rule before the round
/// trip: `StepRegistry::validate_authored_fields`, the very function
/// `update_step` runs at done (one definition, not a restatement of it
/// — the move `boss job list --where` makes with the containment
/// parser). So a missing required field is refused HERE, with the list,
/// rather than as a 422 the caller then guesses against.
pub(crate) fn contract_check(step: &Value, metadata: &Value) -> Result<(), String> {
    let declared: Vec<boss_core::job::StepField> =
        serde_json::from_value(step.get("fields").cloned().unwrap_or_else(|| json!([])))
            .unwrap_or_default();
    boss_jobs::step_registry::StepRegistry::validate_authored_fields(&declared, metadata).map_err(
        |errors| {
            format!(
                "this completion is not the shape the row declares:\n{}\n  the row declares: {}\
                 \n  supply each with `--field <name>=<value>`, or `--field-file <name>=<PATH>` \
                 for a long body",
                errors
                    .iter()
                    .map(|e| format!("  - {e}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
                declares(&declared_fields(step))
            )
        },
    )
}

/// A `draft-design` completion names a design; the DESIGN must name the
/// packet back, or the link closes nothing.
///
/// THE DEFECT (backlog 2c7dd4ab, hit live 2026-09-20). "This design
/// answers that packet" has TWO representations and only one is
/// load-bearing:
///
/// 1. the declared `design-doc.answers` job edge, which
///    `complete-feedback-design-review-on-design-review-decided`
///    follows to complete the packet's `design-review`;
/// 2. the `design_id` field on `draft-design`, which is what completing
///    that step asks for.
///
/// Setting (2) LOOKS like linking the design. The rule cannot follow
/// it. So a hand-linked design is decided, out of the reviewer's queue,
/// and its packet waits forever — which is exactly what happened: David
/// decided design `f2cdff23`, saw it leave his queue, and `6c2eba00`
/// still read `design-review: ready` an hour later. He reasonably
/// concluded his review had been lost. It had not; the two records
/// simply disagreed and nothing reconciled them.
///
/// `boss design --answers` writes BOTH — the edge at filing, and this
/// step's completion when the route has one. This refusal is what
/// stops the other path from producing half of it in silence.
pub(crate) fn design_link_check(packet_id: &str, design: &Value) -> Result<(), String> {
    let answers = crate::design::answers_edge(design);
    let short = &packet_id[..8.min(packet_id.len())];
    let design_short = design
        .get("id")
        .and_then(Value::as_str)
        .map(|i| i[..8.min(i.len())].to_string())
        .unwrap_or_else(|| "?".into());
    match answers {
        Some(a) if a == packet_id => Ok(()),
        Some(other) => Err(format!(
            "design {design_short} answers {} , not {short}. Linking it here would \
             record a second, different claim about what this design decides — and the \
             rule that closes a packet follows the design's OWN edge, so {short} would \
             wait forever while the other packet closed.",
            &other[..8.min(other.len())]
        )),
        None => Err(format!(
            "design {design_short} carries no `answers` edge, so completing this step \
             would link it in a way NOTHING follows: the rule that closes a packet's \
             design-review reads the design's declared edge, not this field. The design \
             would be decided and out of the reviewer's queue while {short} waited \
             forever (backlog 2c7dd4ab).\n  \
             File it through the door that writes both: `boss design <title> --answers \
             {short} ...`. For a design that already exists, record the edge on it \
             first — `PATCH /api/jobs/{design_short}/metadata` with \
             {{\"answers\": \"{packet_id}\"}} — then complete this step. When that \
             design already decides {short} and the build should go ahead as it decides, \
             complete with `--field disposition=recorded` instead: no review opens, and \
             nothing is written onto the design (backlog 52eb2526)."
        )),
    }
}

/// A `draft-design` completed with `disposition = duplicate` names a
/// design that ALREADY answers the item (backlog 2d3cbeb2), so it is
/// judged the other way round from [`design_link_check`]: the design
/// need not answer this packet — it usually answers another one, which
/// is what makes this packet a duplicate — but it must be a design, and
/// it must not be this packet's own answer.
pub(crate) fn covering_design_check(packet_id: &str, design: &Value) -> Result<(), String> {
    let short = &packet_id[..8.min(packet_id.len())];
    let design_short = design
        .get("id")
        .and_then(Value::as_str)
        .map(|i| i[..8.min(i.len())].to_string())
        .unwrap_or_else(|| "?".into());
    let kind = design
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("(no kind)");
    if kind != "design-doc" {
        return Err(format!(
            "{design_short} is a {kind}, not a design-doc. A duplicate names the DESIGN \
             that already answers {short}, in `design_id`, and every reader of the \
             closed item will read it as one."
        ));
    }
    if crate::design::answers_edge(design) == Some(packet_id) {
        return Err(format!(
            "design {design_short} answers {short} itself — it is its answer, not a \
             duplicate of it. Closing on `duplicate` would withdraw the item while its own \
             design waits on a review this skips. Complete the step without a disposition \
             and the review opens."
        ));
    }
    Ok(())
}

/// The design a `draft-design` completion is judged against, read off
/// `stands` — the step as it will stand once `writes` merge onto it
/// ([`as_it_will_stand`]), the same document the completion contract
/// and the row's `ready_when` read. It used to be read off `writes`,
/// and the two differ on an ordinary retry: the merge precedes the
/// status flip, so a refused flip leaves `design_id` and `recorded` on
/// the open step, and a retry carrying neither completed it with the
/// design unread (backlog 52eb2526, review 9c1fa178).
///
/// `None` is no design to judge. The exits whose row lifts `design_id`
/// (`optional_when`: `stale` and `decline`, 7c0fd1e3) owe none, so a
/// stored id is evidence at most and only one this completion GIVES is
/// judged, as before.
fn draft_design_named<'a>(
    step: &Value,
    stands: &'a Value,
    writes: &Map<String, Value>,
) -> Option<&'a str> {
    let owes_none = step
        .get("fields")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|f| f.get("name").and_then(Value::as_str) == Some("design_id"))
        .filter_map(|f| f.get("optional_when"))
        .filter_map(|w| serde_json::from_value::<boss_core::job::OptionalWhen>(w.clone()).ok())
        .any(|w| w.holds(stands));
    if owes_none && !writes.contains_key("design_id") {
        return None;
    }
    stands.get("design_id").and_then(Value::as_str)
}

/// Which check a `draft-design` completion naming `design_id` must pass,
/// chosen by the disposition it completes with. One function, so the
/// choice is testable without a wire.
pub(crate) fn draft_design_check(
    packet_id: &str,
    design: &Value,
    disposition: Option<&str>,
) -> Result<(), String> {
    match disposition {
        // A duplicate names a design that answers something ELSE, so the
        // link check would refuse the one honest exit (2d3cbeb2).
        Some("duplicate") => covering_design_check(packet_id, design),
        Some("recorded") => recorded_design_check(packet_id, design),
        _ => design_link_check(packet_id, design),
    }
}

/// A `draft-design` completed with `disposition = recorded` names a
/// design that already DECIDES the item, and the build goes ahead as it
/// decides (backlog 52eb2526, measured 2026-11-28 by run 89c17cbe).
/// The 2c7dd4ab link check does not apply: its reason is that
/// `design-review` would wait forever on an edge nothing follows, and
/// `design-review` reads `recorded` negatively while `build` opens on it
/// (backlog-item.toml), so nothing on this item waits on the design's
/// edge. Item 86fe25ad was refused against closed design 942dc0ac,
/// which decides several items and names none, and the only way past was
/// a write onto that closed design. The link is recorded on the ITEM, in
/// this step's `design_id`; nothing is written onto the design. It must
/// still be a design, because every reader of the item takes `design_id`
/// as the design that decided it.
///
/// AND IT MUST HAVE DECIDED (review 7567d654 F1): accepting any design
/// opened the build on a question its decider had not answered, while
/// this item's design-review never opened. Decided is the predicate the
/// design-doc row's own `fold` waits on — its review completed, or it
/// asks no question (`no_open_questions = "true"` and no question, the
/// ac141c99 shape) — and a closed design must have reached `published`:
/// the stale-closed designs on the record skipped review, fold and
/// terminal alike, and decided nothing. A status the read did not carry
/// is refused, not assumed open.
pub(crate) fn recorded_design_check(packet_id: &str, design: &Value) -> Result<(), String> {
    let short = &packet_id[..8.min(packet_id.len())];
    let design_short = design
        .get("id")
        .and_then(Value::as_str)
        .map(|i| i[..8.min(i.len())].to_string())
        .unwrap_or_else(|| "?".into());
    let kind = design
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("(no kind)");
    if kind != "design-doc" {
        return Err(format!(
            "{design_short} is a {kind}, not a design-doc. A `recorded` draft names the \
             DESIGN that decides {short}, in `design_id`, and the build goes ahead as that \
             design decides."
        ));
    }
    let status = design
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("(no status)");
    let outcome = design
        .pointer("/metadata/outcome")
        .and_then(Value::as_str)
        .unwrap_or("(none)");
    match (status, outcome) {
        ("open", _) | ("closed", "published") => {}
        ("closed", _) => {
            return Err(format!(
                "design {design_short} closed with outcome {outcome}, not published, so it \
                 decided nothing a `recorded` draft can build on. Name a published design \
                 that decides {short}, or draft one: `boss design <title> --answers {short} ...`."
            ));
        }
        _ => {
            return Err(format!(
                "design {design_short}'s status is {status}, so whether it decided {short} \
                 cannot be judged; a `recorded` draft names a design that has."
            ));
        }
    }
    let review = crate::envelope::steps(design)
        .into_iter()
        .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some("review"));
    let questions = design
        .pointer("/metadata/questions")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let asks_nothing = questions == 0
        && design
            .pointer("/metadata/no_open_questions")
            .and_then(Value::as_str)
            == Some("true");
    let reviewed = review.is_some_and(|r| status_of(r) == "completed");
    if reviewed || asks_nothing {
        return Ok(());
    }
    let open = review.map(open_anchors).unwrap_or_default();
    Err(format!(
        "design {design_short} has not decided yet: its review is {}{}. A `recorded` draft \
         builds on what the design decides, so the build would start on a question its \
         decider has not answered. Decide it on the design review page (/engineering/architecture) \
         first, then record {short} against it.",
        review.map_or("absent", status_of),
        if open.is_empty() {
            String::new()
        } else {
            format!(", question(s) still open: {}", open.join(", "))
        }
    ))
}

/// THE LANDED REVIEW IS AN INDEPENDENT ONE, ON THE RECORD (backlog
/// c851ed24, review fe7b1b1e F5). Option A (bd331d38) lets a car no rule
/// held board unreviewed and owe its review after it lands; completing
/// `landed-review` is what lets the car close `merged` and its item
/// close with it. Every agent signs `agent-claude`, so the actor proves
/// nothing about who read the change. The step must carry the run
/// `boss dispatch` claimed it for (`agent_run`), and that run must not
/// be the car's own builder run — the line `review_verdict::vouches`
/// already draws for a held car. `None` for every other step and kind.
pub(crate) fn landed_review_refusal(packet: &Value, step: &Value) -> Option<String> {
    use boss_jobs::car::LANDED_REVIEW_SLUG;
    let slug = step.get("spec_slug").and_then(Value::as_str);
    if kind_of(packet) != boss_jobs::regions::CAR_KIND || slug != Some(LANDED_REVIEW_SLUG) {
        return None;
    }
    let run_of = |v: &Value| {
        v.get("metadata")
            .and_then(|m| m.get(crate::gate::AGENT_RUN_KEY))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let id = crate::envelope::job_id(packet).unwrap_or("?");
    let id8 = &id[..id.len().min(8)];
    match (run_of(step), run_of(packet)) {
        (None, _) => Some(format!(
            "car {id8}'s `{LANDED_REVIEW_SLUG}` names no reviewer run — the record would not \
             show who read the change. Dispatch one: `boss dispatch {id8} --step \
             {LANDED_REVIEW_SLUG}`, and complete the step as that run (reviewer rules 9); \
             nothing written"
        )),
        (Some(reviewer), Some(builder)) if reviewer == builder => Some(format!(
            "car {id8}'s `{LANDED_REVIEW_SLUG}` is held by run {}, the run that built this car \
             — a builder's own review is no independent one. Release the step (`boss step \
             release {id8} --step {LANDED_REVIEW_SLUG} --why '<why>'`) and dispatch a \
             reviewer; nothing written",
            &reviewer[..reviewer.len().min(8)]
        )),
        _ => None,
    }
}

pub(crate) async fn complete(
    wire: &Wire,
    packet_ref: &str,
    slug: &str,
    given: &[Given],
) -> Result<()> {
    let packet = wire.resolve(packet_ref, None).await?;
    let step = open_step(&packet, slug).map_err(|e| anyhow!("{e}"))?;
    if let Some(why) = landed_review_refusal(&packet, step) {
        bail!("boss step complete: REFUSED — {why}");
    }
    // The kind's own fields, from the registry the API validates
    // against. Best-effort: if the read fails the verb falls back to
    // the row alone, which is how it behaved before — a door that
    // cannot reach the registry should be no worse than it was, not
    // refuse outright.
    let kind = step.get("kind").and_then(Value::as_str).unwrap_or_default();
    let from_kind = match wire.step_types().await {
        Ok(types) => kind_fields(&types, kind),
        Err(_) => Vec::new(),
    };
    let writes = field_writes_against(step, given, from_kind)
        .map_err(|e| anyhow!("{} `{slug}`: {e}", short(&packet)))?;
    // A `draft-design` completion names a design; the design must name
    // the packet back, or the link closes nothing (backlog 2c7dd4ab).
    // Checked here rather than left to the rule, because the rule's
    // silence is the whole defect: a hand-linked design is decided, out
    // of the reviewer's queue, and its packet waits forever.
    // Judged on the merged document, like the contract below it.
    let stands = as_it_will_stand(step, &writes);
    if slug == "draft-design"
        && let Some(design_ref) = draft_design_named(step, &stands, &writes)
    {
        let design = wire.resolve(design_ref, None).await?;
        let packet_id = crate::envelope::job_id(&packet)
            .context("the packet has no id")?
            .to_string();
        draft_design_check(
            &packet_id,
            &design,
            stands.get("disposition").and_then(Value::as_str),
        )
        .map_err(|e| anyhow!("{} `{slug}`: {e}", short(&packet)))?;
    }
    // Merged, not replaced — the step keeps its `procedure`, its
    // `agent` block and its audience — and the MERGED document is what
    // the registry judges, exactly as the API judges it after its own
    // merge. Judged HERE, before the first of the two writes, so a
    // completion the row would refuse at done never leaves its fields
    // half-written on an open step.
    contract_check(step, &stands).map_err(|e| anyhow!("{} `{slug}`: {e}", short(&packet)))?;
    let jid = crate::envelope::job_id(&packet).context("the packet has no id")?;
    let sid = step_id(step)?;
    wire.complete_step(jid, step, &writes).await?;

    let after = wire.packet(jid).await?;
    confirm_completed(step_after(&after, sid)?, &writes)?;
    let names = writes.keys().cloned().collect::<Vec<_>>().join(", ");
    println!(
        "boss step complete: {} \"{}\" — `{slug}` completed{}\n  {}",
        short(&packet),
        title_of(&packet),
        if names.is_empty() {
            String::new()
        } else {
            format!(" with {names}")
        },
        standing(&after)
    );
    Ok(())
}

// ----------------------------------------------------------------------
// `boss step release` — hand a claimed step back to its station.
//
// WHY (backlog e871febf). The clock rule
// `an-abandoned-step-is-reclaimed-when-its-run-died` frees a claimed
// step by asking whether the run NAMED ON IT died — and a step that
// carries no `agent_run` edge is, correctly, left alone forever:
// nothing names its executor, so nothing there can tell abandoned from
// busy. That is exactly the population the rule was written for. On
// 2026-09-19 a session orphaned fifteen runs, twelve of them holding a
// step that was built, gated green and never handed back; the edge
// only began being written that day (dd6d44b7), so those steps carry
// none. Measured on the live board 2026-09-22: of twenty claimed
// agent-workable steps, three carry no edge and have stood since the
// 19th. Small — which is why this is a VERB and not a sweep. A sweep
// is a hand that leaves nothing behind; a verb is a door the next
// operator finds when a step is stuck for a reason no rule covers.
//
// IT IS A HAND, AND IT SAYS SO. The clock rule records `reclaimed`
// with the death it measured. This records `released` with the reason
// a person gave, under a different key, because the two are different
// claims about the record: one is evidence, the other is testimony.
// ----------------------------------------------------------------------

/// Where a hand-release's evidence lands on the freed step —
/// deliberately not the clock rule's `reclaimed` (see the section
/// header): a reader must be able to tell which one freed the step.
/// Core's constant since backlog ff0f0ff5, because the dispatcher now
/// reads it too (`boss_jobs::step_release`): one spelling, two readers.
pub(crate) const RELEASED_KEY: &str = boss_jobs::step_release::KEY;

/// The status a claim moves a step from, and the one it moves back to
/// — the pair `claim_step`'s CAS uses, so a release is a restoration
/// rather than a new routing opinion.
const CLAIMED_STATUS: &str = "active";
const WAITING_STATUS: &str = "ready";

/// The `slug` step, CLAIMED. A `ready` step is already where a release
/// puts one, and a terminal step is nobody's — writing the evidence on
/// either would record a takeover of work no one held.
pub(crate) fn releasable<'a>(packet: &'a Value, slug: &str) -> Result<&'a Value, String> {
    let step = crate::envelope::step_named(packet, slug, |s| status_of(s) == CLAIMED_STATUS)?
        .ok_or_else(|| {
            format!(
                "packet {} ({}) has no `{slug}` step — {}",
                short(packet),
                kind_of(packet),
                standing(packet)
            )
        })?;
    if status_of(step) == CLAIMED_STATUS {
        return Ok(step);
    }
    // With no active claim, describe the open duty if the slug was reused.
    let step = crate::envelope::step_named(packet, slug, is_open)?.unwrap_or(step);
    Err(format!(
        "packet {}'s `{slug}` is {} — a release hands back a step somebody HOLDS, and \
         nothing to release here; {}",
        short(packet),
        status_of(step),
        standing(packet)
    ))
}

/// The metadata merge body: the run edge CLEARED, and one evidence
/// object saying who took the step back, from which run, and why.
///
/// THE NULL IS THE WHOLE POINT. `update_step` refuses a PUT that
/// carries any metadata (e39a9d2a; it carried `agent_run`
/// forward on omission before that, b91a2103), so the only door that
/// can clear the edge is `PATCH .../steps/{id}/metadata`, where an
/// explicit null deletes the key. Leaving a dead run named on a freed
/// step is not cosmetic: `agent-run-delivers-when-its-step-is-done`
/// follows that edge, so a step completed later would deliver onto a
/// run that is closed and dead.
pub(crate) fn release_patch(step: &Value, why: &str, by: Option<&str>, at: &str) -> Value {
    // The run it names, else the one the last release kept: this record
    // replaces that one whole (backlog 6d28de49).
    let from_run = step
        .get("metadata")
        .and_then(boss_jobs::step_release::last_run);
    // The holder it is taken FROM, which the dispatcher's capability
    // pick leaves out while another agent serves the step's pair — else
    // its hash of the step id re-nominates the step straight back to
    // that holder (backlog ff0f0ff5).
    let from = step.get("assignee_id").cloned().unwrap_or(Value::Null);
    let mut body = Map::new();
    body.insert(boss_jobs::agent_runs::EDGE_KEY.to_string(), Value::Null);
    body.insert(
        RELEASED_KEY.to_string(),
        json!({
            "why": why.trim(),
            "by": by.map(|b| json!(b)).unwrap_or(Value::Null),
            "at": at,
            boss_jobs::step_release::FROM_RUN: from_run,
            boss_jobs::step_release::FROM: from,
        }),
    );
    Value::Object(body)
}

/// The status write: `ready`, nobody's, and NO metadata. The PUT
/// replaces metadata wholesale, so omitting it keeps the stored
/// document — which the merge door has already cleared.
pub(crate) fn release_status() -> Value {
    json!({ "status": WAITING_STATUS, "assignee_id": Value::Null })
}

/// A 204 is a claim; the read-back is the fact. Four ways a release
/// half-happens, each named.
pub(crate) fn confirm_released(step: &Value, why: &str) -> Result<(), String> {
    if status_of(step) != WAITING_STATUS {
        return Err(format!(
            "the API answered but the step reads back {} — it was not released",
            status_of(step)
        ));
    }
    if let Some(who) = step.get("assignee_id").and_then(Value::as_str) {
        return Err(format!(
            "the step reads back `{WAITING_STATUS}` but is still assigned to {who:?} — the \
             station cannot hand out work somebody still holds"
        ));
    }
    if let Some(run) = step
        .pointer(&format!("/metadata/{}", boss_jobs::agent_runs::EDGE_KEY))
        .and_then(Value::as_str)
    {
        return Err(format!(
            "the step still names `{}` {run} — the merge door's null did not take, and the \
             next completion would deliver onto that run (b91a2103)",
            boss_jobs::agent_runs::EDGE_KEY
        ));
    }
    let recorded = step
        .pointer(&format!("/metadata/{RELEASED_KEY}/why"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if recorded != why.trim() {
        return Err(format!(
            "the step reads back {recorded:?} as the reason — not what was sent, so the \
             record would not say why this step came free"
        ));
    }
    Ok(())
}

pub(crate) async fn release_step(
    wire: &Wire,
    packet_ref: &str,
    slug: &str,
    why: &str,
    detach_verdict: Option<&str>,
) -> Result<()> {
    if why.trim().is_empty() {
        bail!(
            "--why is blank — the reason is the whole artifact a release leaves, and a step \
             that came free with nothing behind it reads to the next operator exactly like \
             the stall it was"
        );
    }
    let packet = wire.resolve(packet_ref, None).await?;
    if detach_verdict.is_some()
        && (kind_of(&packet), slug) != ("ship-a-change", boss_jobs::car::REVIEW_SLUG)
    {
        bail!("--detach-verdict takes a verdict off a car's `review` step; nothing was written");
    }
    let step = releasable(&packet, slug).map_err(|e| anyhow!("{e}"))?;
    let jid = crate::envelope::job_id(&packet).context("the packet has no id")?;
    let sid = step_id(step)?;
    let held_by = holder(step);
    // The clear FIRST: if the status write then fails, the step is
    // still claimed and carries an annotation, which is a smaller
    // wrong than a step handed out while a dead run is named on it.
    // The record stamp through the one sanctioned wall source
    // (`boss_clock_client::wall_now`), never a second Utc::now() of
    // this module's own — the rule `no-wallclock` states.
    let mut patch = release_patch(
        step,
        why,
        wire.caller_id(),
        &boss_clock_client::wall_now().to_rfc3339(),
    );
    if let Some(run) = detach_verdict {
        patch[boss_jobs::detached_verdict::KEY] = json!({ "run": run.trim() });
    }
    wire.patch_step_metadata(jid, sid, patch).await?;
    // A claimed step is freed only by a PUT naming its claim (backlog
    // 7b5195ea); the clear above writes no claim key, so the id read
    // with the step is still the one it holds.
    let freed = wire
        .put_step(
            jid,
            sid,
            boss_jobs::flow_resources::exiting(step, release_status()),
        )
        .await;
    // The merge has landed, so its failure is never only the PUT's (review
    // b10a6b8c F3; builder rule 21.7): name what landed and what is left.
    if let Err(e) = freed {
        let detached = detach_verdict
            .map(|run| format!(", and detached the verdict of review run {}", run.trim()))
            .unwrap_or_default();
        bail!(
            "boss step release: PARTIAL — the merge landed on step `{slug}` of {}: its \
             `released` record, the cleared `{}`{detached}. The status write that hands it back \
             did not: {e:#}. The step may still read {} and held by {held_by}. Run the same \
             `boss step release` again to finish it: the server reads the record it already \
             holds and changes nothing more.",
            short(&packet),
            boss_jobs::agent_runs::EDGE_KEY,
            status_of(step),
        );
    }

    let after = wire.packet(jid).await?;
    confirm_released(step_after(&after, sid)?, why).map_err(|e| anyhow!("{e}"))?;
    println!(
        "boss step release: {} \"{}\" — `{slug}` released (was held by {held_by})\n  why: {}\n  \
         {}",
        short(&packet),
        title_of(&packet),
        why.trim(),
        standing(&after)
    );
    Ok(())
}

// ----------------------------------------------------------------------
// `boss step unname` — a READY nomination handed back to its station
// (backlog b42b4a8c).
//
// THE NAMES OUTLIVED THEIR WRITER. The matchmaker named ~1078 ready
// backlog-item steps (measured 2026-11-12 15:0xZ by b42b4a8c's triage)
// and was deleted by e1eaf72b; nothing re-names them, and nothing takes
// the names off either: `release` refuses a ready step, correctly — it
// hands back a step somebody HOLDS. A name on a ready step is the claim
// door's `handed_to_actor` grant (`station_claim.rs`), so it decides who
// may take the step; this verb removes that grant and leaves the
// station's role rule alone to decide (design 305cf4ce).
//
// SAME RECORD AS A RELEASE. `release_patch` and `confirm_released`
// write and judge the step exactly as `boss step release` does — one
// `released` object, the run edge nulled — so the dispatcher's
// `released.from` reader and every page read one shape.
// ----------------------------------------------------------------------

/// What one `boss step unname` pass found and did. `unnamed` is what a
/// dry run WOULD unname; `failed` is a write that did not read back,
/// which stops the pass.
#[derive(Debug, Default)]
pub(crate) struct Unnamed {
    /// Every cohort step by (packet kind, step slug, holder spelling).
    pub(crate) cohort: std::collections::BTreeMap<(String, String, String), usize>,
    pub(crate) unnamed: Vec<String>,
    pub(crate) refused: Vec<String>,
    pub(crate) skipped: Vec<String>,
    pub(crate) failed: Vec<String>,
    pub(crate) dry_run: bool,
}

/// One cohort step's judgement, before any write.
#[derive(Debug, PartialEq, Eq)]
enum UnnameVerdict {
    Unname,
    Refuse(String),
    Skip(String),
}

/// Is `step` this pass's: named to one of `names`, of slug `slug` when
/// one is given, and not terminal — a completed step keeps the name of
/// whoever did it, and that is history, not a nomination.
fn in_unname_cohort(step: &Value, names: &[String], slug: Option<&str>) -> bool {
    let named = step
        .get("assignee_id")
        .and_then(Value::as_str)
        .is_some_and(|who| names.iter().any(|n| n == who));
    let slug_ok = slug.is_none_or(|s| step.get("spec_slug").and_then(Value::as_str) == Some(s));
    named && slug_ok && !matches!(status_of(step), "completed" | "skipped")
}

/// PURE: the judgement, given the run the step names as it was read —
/// `None` for no edge, else its id and its packet status (or why that
/// could not be read).
fn judge_unname(step: &Value, run: Option<(&str, Result<String, String>)>) -> UnnameVerdict {
    match status_of(step) {
        WAITING_STATUS => {}
        CLAIMED_STATUS => {
            return UnnameVerdict::Refuse(
                "is claimed — handing back a step somebody HOLDS is `boss step release`'s, \
                 on a reading of its run"
                    .into(),
            );
        }
        other => return UnnameVerdict::Skip(format!("is {other}, not ready")),
    }
    match run {
        None => UnnameVerdict::Unname,
        Some((_, Ok(status))) if matches!(status.as_str(), "closed" | "cancelled") => {
            UnnameVerdict::Unname
        }
        Some((id, Ok(status))) => UnnameVerdict::Refuse(format!(
            "names run {id}, which reads {status} — an executor was dispatched to it and has \
             not claimed it yet, and only a closed run is no executor"
        )),
        Some((id, Err(why))) => UnnameVerdict::Refuse(format!(
            "names run {id}, which could not be read ({why}) — an unread run is not a dead one"
        )),
    }
}

/// The step-metadata keys each write is judged on (the merge door and
/// the PUT both read [`boss_jobs::step_metadata_write::EXPECT_HEADER`],
/// cd1f68c6): the run edge and the release record as the verb last read
/// or wrote them, and no resource claim. A dispatch that stamps a run, or
/// a pool claim, between the read and the write moves one of them, and
/// the write is refused as the step race instead of landing over it.
fn unname_expectation(edge: Value, released: Value) -> Map<String, Value> {
    let mut expect = Map::new();
    expect.insert(boss_jobs::agent_runs::EDGE_KEY.to_string(), edge);
    expect.insert(RELEASED_KEY.to_string(), released);
    expect.insert(
        boss_jobs::flow_resources::TOKEN_KEY.to_string(),
        Value::Null,
    );
    expect
}

/// The name write: the ASSIGNEE only, never `release_status`'s
/// `status: ready`. The step is already ready, so the status is no
/// change — and a bare claim moves status and holder and no metadata
/// (6ec22d71), so no expectation can see one landing between the read
/// and this PUT. Sent with `status: ready` it would put that claim back
/// to ready in silence; sent without, a raced claim reads back `active`
/// and [`confirm_released`] names it.
fn unname_status() -> Value {
    json!({ "assignee_id": Value::Null })
}

/// Every spelling the agents registry ties to `holder`. A holder it does
/// not hold is a person (or nobody), and a registry that cannot be read
/// whole is no evidence either way — both refused before the cohort is.
/// The agents registry, the one record of who is an agent. Shared by
/// `unname` (the holder must be one) and `ask-human` (the addressee
/// must not be one); each judges the roster's completeness itself.
async fn agents_registry(wire: &Wire) -> Result<Value> {
    wire.call(reqwest::Method::GET, "/api/agents", None)
        .await
        .context("reading the agents registry, which says who is an agent")?
        .context("the agents registry read back empty")
}

/// Is `who` a person? No row and no machine spelling, by the roster the
/// registry answers whole; one that cannot say is an error, never a yes.
pub(crate) async fn is_a_person(wire: &Wire, who: &str) -> Result<bool> {
    let agents = agents_registry(wire).await?;
    ask_human::why_an_agent(&agents, who)
        .map(|agent| agent.is_none())
        .map_err(|e| anyhow!("{e}"))
}

async fn holder_spellings(wire: &Wire, holder: &str) -> Result<Vec<String>> {
    let agents = agents_registry(wire).await?;
    let rows = agents
        .get("data")
        .and_then(Value::as_array)
        .context("the agents registry answered no rows")?;
    if let Some(total) = agents.get("total").and_then(Value::as_u64)
        && total != rows.len() as u64
    {
        bail!(
            "the agents registry answered {} of {total} rows — an incomplete roster cannot \
             say who is an agent",
            rows.len()
        );
    }
    crate::factory::spellings(&agents, holder.trim()).ok_or_else(|| {
        anyhow!(
            "{holder:?} is not in the agents registry — a person's nomination is a person's \
             to hand back, not this verb's"
        )
    })
}

/// The packets a pass reads: one `--packet`, or every open one of
/// `--kind` (slim rows: id, kind, and each step's slug, status, holder).
async fn unname_rows(wire: &Wire, args: &UnnameArgs) -> Result<Vec<Value>> {
    match (&args.packet, &args.kind) {
        (Some(p), kind) => Ok(vec![wire.resolve(p, kind.as_deref()).await?]),
        (None, Some(kind)) => wire.open_rows(Some(kind)).await,
        (None, None) => bail!("name a packet kind (--kind) or one packet (--packet)"),
    }
}

/// PURE: the steps among `touched` that read back ready and NAMED again
/// — a dispatcher still nominating, which e1eaf72b retired.
pub(crate) fn named_again(rows: &[Value], touched: &[String]) -> Vec<String> {
    rows.iter()
        .flat_map(|p| {
            crate::envelope::steps(p).into_iter().filter_map(move |s| {
                let id = s.get("id").and_then(Value::as_str)?;
                let who = s.get("assignee_id").and_then(Value::as_str)?;
                (touched.iter().any(|t| t == id) && status_of(s) == WAITING_STATUS).then(|| {
                    format!(
                        "{} `{}` named to {who}",
                        short(p),
                        s.get("spec_slug").and_then(Value::as_str).unwrap_or("?")
                    )
                })
            })
        })
        .collect()
}

/// One step's two writes and its read-back. `Ok(false)` is the step race
/// lost at the merge — nothing landed.
async fn unname_one(wire: &Wire, jid: &str, step: &Value, why: &str) -> Result<bool> {
    let sid = step_id(step)?;
    let read = |k: &str| {
        step.pointer(&format!("/metadata/{k}"))
            .cloned()
            .unwrap_or(Value::Null)
    };
    let patch = release_patch(
        step,
        why,
        wire.caller_id(),
        &boss_clock_client::wall_now().to_rfc3339(),
    );
    let released = patch.get(RELEASED_KEY).cloned().unwrap_or(Value::Null);
    let merged = wire
        .call_expecting(
            reqwest::Method::PATCH,
            &format!("/api/jobs/{jid}/steps/{sid}/metadata"),
            Some(patch),
            &unname_expectation(read(boss_jobs::agent_runs::EDGE_KEY), read(RELEASED_KEY)),
        )
        .await;
    match merged {
        Ok(_) => {}
        Err(e) if crate::dispatch::lost_the_step_race(&e) => return Ok(false),
        Err(e) => return Err(e),
    }
    wire.call_expecting(
        reqwest::Method::PUT,
        &format!("/api/jobs/{jid}/steps/{sid}"),
        Some(unname_status()),
        &unname_expectation(Value::Null, released),
    )
    .await
    .context("the release record landed, and the name write after it did not")?;
    let after = wire.packet(jid).await?;
    confirm_released(step_after(&after, sid)?, why).map_err(|e| anyhow!("{e}"))?;
    Ok(true)
}

/// `boss step unname`: judge every cohort step on a fresh read, write
/// the ones judged free, read each back, then read the cohort once more.
pub(crate) async fn unname_steps(wire: &Wire, args: &UnnameArgs) -> Result<Unnamed> {
    let why = args.why.trim();
    if why.is_empty() {
        bail!(
            "--why is blank — the reason is the whole artifact this verb leaves on each step, \
             and a name that vanished with nothing behind it reads like a lost claim"
        );
    }
    let names = holder_spellings(wire, &args.holder).await?;
    let slug = args.step.as_deref();
    let rows = unname_rows(wire, args).await?;
    let mut done = Unnamed {
        dry_run: args.dry_run,
        ..Unnamed::default()
    };
    let mut picked: Vec<(String, String)> = Vec::new();
    for packet in &rows {
        let Some(jid) = crate::envelope::job_id(packet) else {
            continue;
        };
        for step in crate::envelope::steps(packet) {
            if !in_unname_cohort(step, &names, slug) {
                continue;
            }
            let key = (
                kind_of(packet).to_string(),
                step.get("spec_slug")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
                    .to_string(),
                holder(step),
            );
            *done.cohort.entry(key).or_default() += 1;
            picked.push((jid.to_string(), step_id(step)?.to_string()));
        }
    }
    picked.sort();
    picked.truncate(args.limit.unwrap_or(usize::MAX));

    let mut touched = Vec::new();
    for (jid, sid) in &picked {
        // Judged on a FRESH read, never on the listing: the listing is
        // slim (no metadata, so no run edge) and may be minutes old by
        // the thousandth step.
        let packet = wire.packet(jid).await?;
        let step = step_after(&packet, sid)?;
        let label = format!(
            "{} `{}`",
            short(&packet),
            step.get("spec_slug").and_then(Value::as_str).unwrap_or("?")
        );
        if !in_unname_cohort(step, &names, slug) {
            done.skipped.push(format!(
                "{label} left the cohort since it was listed ({}, held by {})",
                status_of(step),
                holder(step)
            ));
            continue;
        }
        let edge = step
            .pointer(&format!("/metadata/{}", boss_jobs::agent_runs::EDGE_KEY))
            .and_then(Value::as_str);
        // A packet's `status` is the same key `status_of` reads off a
        // step: the run's open, or its closed.
        let run = match edge {
            None => None,
            Some(id) => Some((
                id,
                wire.packet(id)
                    .await
                    .map(|p| status_of(&p).to_string())
                    .map_err(|e| format!("{e:#}")),
            )),
        };
        match judge_unname(step, run) {
            UnnameVerdict::Skip(w) => done.skipped.push(format!("{label} {w}")),
            UnnameVerdict::Refuse(w) => done.refused.push(format!("{label} {w}")),
            UnnameVerdict::Unname if args.dry_run => done.unnamed.push(label),
            UnnameVerdict::Unname => match unname_one(wire, jid, step, why).await {
                Ok(true) => {
                    done.unnamed.push(label);
                    touched.push(sid.clone());
                }
                // A verdict that stands is the car's, not a failed write.
                Err(e) if format!("{e:#}").contains(boss_jobs::detached_verdict::REFUSED) => {
                    done.refused.push(format!("{label}: {e:#}"));
                }
                Ok(false) => done.refused.push(format!(
                    "{label} moved between the read and the write — nothing landed over it; \
                     read it again"
                )),
                Err(e) => {
                    // A write that does not read back stops the pass: a
                    // bulk write failing the same way a thousand times
                    // is one fault recorded a thousand times.
                    done.failed.push(format!("{label}: {e:#}"));
                    break;
                }
            },
        }
    }

    // THE READ-BACK GUARD, once per pass. The matchmaker that wrote
    // these names is deleted on main (e1eaf72b, train #1713); a step
    // named again within the pass is the evidence it still runs here.
    if !touched.is_empty() {
        let after = unname_rows(wire, args).await?;
        done.failed
            .extend(named_again(&after, &touched).into_iter().map(|line| {
                format!(
                    "{line} again after this pass unnamed it — a dispatcher still nominates \
                     (the matchmaker e1eaf72b retired); read the dispatcher's build before \
                     another pass"
                )
            }));
    }
    Ok(done)
}

fn print_unnamed(args: &UnnameArgs, done: &Unnamed) {
    let scope = match (&args.packet, &args.kind) {
        (Some(p), _) => format!("packet {p}"),
        (None, Some(k)) => format!("open {k} packets"),
        (None, None) => "nothing".to_string(),
    };
    let step = args
        .step
        .as_deref()
        .map(|s| format!(", step `{s}`"))
        .unwrap_or_default();
    let dry = if done.dry_run {
        " — DRY RUN, nothing written"
    } else {
        ""
    };
    println!(
        "boss step unname: steps named to {} on {scope}{step}{dry}",
        args.holder.trim()
    );
    println!("  cohort (kind, step, holder: steps):");
    for ((kind, slug, who), n) in &done.cohort {
        println!("    {kind:<16} {slug:<16} {who:<24} {n}");
    }
    let verb = if done.dry_run {
        "would unname"
    } else {
        "unnamed"
    };
    println!("  {verb}: {}", done.unnamed.len());
    for (word, lines) in [
        ("refused", &done.refused),
        ("skipped", &done.skipped),
        ("FAILED", &done.failed),
    ] {
        println!("  {word}: {}", lines.len());
        for line in lines {
            println!("    - {line}");
        }
    }
    println!("  why: {}", args.why.trim());
}

const STEP_NOMINATIONS: &str = "step_nominations";

fn packet_nomination<'a>(packet: &'a Value, slug: &str) -> Option<&'a Value> {
    packet["metadata"].get(STEP_NOMINATIONS)?.get(slug)
}

async fn record_human_nomination(
    wire: &Wire,
    jid: &str,
    packet: &Value,
    slug: &str,
    requested: &Value,
) -> Result<()> {
    use boss_jobs::conditional_metadata::{Command, Expected};

    let observed = packet["metadata"].get(STEP_NOMINATIONS);
    let mut entries = match observed {
        None | Some(Value::Null) => Map::new(),
        Some(entries) => entries
            .as_object()
            .cloned()
            .context("packet metadata step_nominations must be an object")?,
    };
    entries.insert(slug.to_string(), requested.clone());

    // The packet merge works on top-level keys. Guard the whole map so
    // the write preserves another step's intent even if its writer races us.
    let command = Command {
        contract_version: 2,
        idempotency_key: uuid::Uuid::new_v4(),
        expected: [(
            STEP_NOMINATIONS.to_string(),
            Expected {
                present: observed.is_some(),
                value: observed.cloned().unwrap_or(Value::Null),
            },
        )]
        .into(),
        patch: Map::from_iter([(STEP_NOMINATIONS.to_string(), Value::Object(entries))]),
        immutable_keys: vec![],
        expected_step: None,
        guarded_keys: vec![],
    };
    let receipt = wire
        .call(
            reqwest::Method::POST,
            &format!("/api/jobs/{jid}/metadata/conditional"),
            Some(serde_json::to_value(command)?),
        )
        .await
        .with_context(|| format!("packet nomination intent for {jid} `{slug}` is unconfirmed"))?;
    if receipt
        .as_ref()
        .and_then(|receipt| receipt.get("job"))
        .and_then(|job| packet_nomination(job, slug))
        != Some(requested)
    {
        bail!("the packet merge receipt did not confirm nomination intent for {jid} `{slug}`");
    }
    Ok(())
}

/// A car's review already decided at the head it stands at is nominated
/// to nobody (backlog 6d28de49): `boss dispatch` refuses it to whoever it
/// is handed to, and what is owed is the repair or the release its
/// refusal names. The nominating rules judge the same verdict
/// (`car_release::decided_at`); this is the hand's door, which put car
/// 360f2842's decided review in a reviewer's queue twice. Best-effort on
/// the READ only, as the dispatch door is, since that door judges the
/// verdict again before anything is claimed.
async fn refuse_decided_review(wire: &Wire, packet: &Value, slug: &str) -> Result<()> {
    if packet.get("kind").and_then(Value::as_str) != Some(boss_jobs::regions::CAR_KIND)
        || slug != boss_jobs::car::REVIEW_SLUG
    {
        return Ok(());
    }
    let Some(prior) = boss_jobs::car_release::reviewer_of_record(packet) else {
        return Ok(());
    };
    match wire.packet(prior).await {
        Ok(run) => match crate::dispatch::review_already_decided(packet, &run) {
            Some(decided) => bail!(
                "boss step nominate: REFUSED — {} Nothing was nominated.",
                crate::dispatch::decided_review_refusal(packet, &decided)
            ),
            None => Ok(()),
        },
        Err(e) => {
            eprintln!(
                "boss step nominate: could not read the review step's last run {prior} ({e:#}) \
                 — whether its verdict already decides this head is not judged here"
            );
            Ok(())
        }
    }
}

/// The annotation records intent even when the existing assignment door
/// refuses the PUT. Human-only intent belongs to the packet (design 1255223d).
pub(crate) async fn nominate_step(
    wire: &Wire,
    packet_ref: &str,
    slug: &str,
    assignee: &str,
    why: &str,
) -> Result<()> {
    if assignee.trim().is_empty() || why.trim().is_empty() {
        bail!("nomination requires a nonblank --assignee and --why");
    }
    let packet = wire.resolve(packet_ref, None).await?;
    let step = open_step(&packet, slug).map_err(|e| anyhow!("{e}"))?;
    if status_of(step) != WAITING_STATUS {
        bail!("only a READY step can be nominated; {}", standing(&packet));
    }
    refuse_decided_review(wire, &packet, slug).await?;
    let jid = crate::envelope::job_id(&packet).context("the packet has no id")?;
    let sid = step_id(step)?;
    let requested = json!({
        "assignee_id": assignee.trim(), "why": why.trim(),
        "by": wire.caller_id(), "at": boss_clock_client::wall_now().to_rfc3339(),
    });
    let human_only = boss_jobs::human_only::declared(&step["metadata"]);
    if human_only {
        record_human_nomination(wire, jid, &packet, slug, &requested).await?;
    } else {
        wire.patch_step_metadata(jid, sid, json!({"nomination_requested": requested}))
            .await?;
    }
    let assignment = wire
        .put_step(jid, sid, json!({"assignee_id": assignee.trim()}))
        .await;
    if human_only {
        assignment.with_context(|| {
            format!("nomination intent was recorded on packet {jid} for `{slug}`. Assignment is unconfirmed")
        })?;
    } else {
        assignment?;
    }
    let readback = "nomination writes were acknowledged, but readback failed";
    let after = wire.packet(jid).await.context(readback)?;
    let observed = step_after(&after, sid).context(readback)?;
    let intent = if human_only {
        packet_nomination(&after, slug)
    } else {
        observed.pointer("/metadata/nomination_requested")
    };
    if observed.get("assignee_id").and_then(Value::as_str) != Some(assignee.trim())
        || intent != Some(&requested)
    {
        bail!(
            "nomination readback does not match the requested holder and reason; {}",
            standing(&after)
        );
    }
    println!(
        "boss step nominate: {} `{slug}` assigned to {}\n  why: {}\n  {}",
        short(&packet),
        assignee.trim(),
        why.trim(),
        standing(&after)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn hold_reserved(
        wire: &Wire,
        car: &str,
        reason: &str,
        reserved_for: Option<&str>,
    ) -> Result<()> {
        hold_inner(
            wire,
            car,
            Some(reason),
            reserved_for,
            &Releaser::default(),
            |_| Ok("1".repeat(40)),
        )
        .await
    }

    /// `field_writes_against` with no kind fields — the tests'
    /// shorthand. It was a top-level `pub(crate)` read only by these
    /// tests, dead in the bin's normal cfg, which `--all-targets` found
    /// and `--tests` never compiled that way (backlog 7e535a67).
    fn field_writes(step: &Value, given: &[Given]) -> Result<Map<String, Value>, String> {
        field_writes_against(step, given, Vec::new())
    }

    fn field(name: &str, field_type: &str, required: bool) -> Value {
        json!({ "name": name, "field_type": field_type, "required": required })
    }

    /// The backlog-item triage step, verbatim in shape from the live
    /// packet this car was briefed on (0d2e1655, workflow v2).
    fn backlog_triage(status: &str) -> Value {
        json!({
            "id": "11111111-1111-1111-1111-111111111111",
            "spec_slug": "triage",
            "status": status,
            "assignee_id": "claude@algedonic.dev",
            "fields": [
                field("disposition", "verify|design|build|duplicate|stale|decline", true),
                field("evidence", "string", true),
                field("context_md", "string", false),
                field("proposed", "string", false),
            ],
            "metadata": { "audience": { "role": "platform-admin" }, "authority_role": "platform-admin" },
        })
    }

    /// The user-feedback triage step (54f0ab33, workflow v1): a
    /// different enum, and `finding` where the backlog-item has
    /// `evidence`.
    fn feedback_triage() -> Value {
        json!({
            "id": "22222222-2222-2222-2222-222222222222",
            "spec_slug": "triage",
            "status": "ready",
            "fields": [
                field("disposition", "reproduce|design|build|duplicate|needs-info|decline", true),
                field("finding", "string", false),
            ],
            "metadata": { "authority_role": "platform-admin" },
        })
    }

    fn step(slug: &str, status: &str) -> Value {
        json!({ "id": format!("s-{slug}"), "spec_slug": slug, "status": status,
                "metadata": { "authority_role": "platform-admin" } })
    }

    fn packet(kind: &str, steps: Vec<Value>) -> Value {
        json!({
            "id": "0d2e1655-02c0-47d1-942a-5c8ae661f27f",
            "kind": kind,
            "status": "open",
            "title": "Retro: ten hand-built step PUTs",
            "metadata": {},
            "steps": steps,
        })
    }

    #[test]
    fn nomination_is_a_named_door_with_a_required_reason() {
        let command =
            <StepAction as clap::Subcommand>::augment_subcommands(clap::Command::new("step"));
        let matches = command.clone().try_get_matches_from([
            "step",
            "nominate",
            "2f7b8c00",
            "--step",
            "build",
            "--assignee",
            "agent-codex",
            "--why",
            "registered executor now owns the supported lane",
        ]);
        assert!(matches.is_ok(), "{matches:?}");
        assert!(
            command
                .try_get_matches_from([
                    "step",
                    "nominate",
                    "2f7b8c00",
                    "--step",
                    "build",
                    "--assignee",
                    "agent-codex",
                ])
                .is_err()
        );
    }

    // ------------------------------------------------------------------
    // Reading the row
    // ------------------------------------------------------------------

    #[test]
    fn the_declared_fields_are_read_off_the_step_in_the_rows_order() {
        let fields = declared_fields(&backlog_triage("ready"));
        assert_eq!(
            fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
            vec!["disposition", "evidence", "context_md", "proposed"]
        );
        assert!(fields[0].required && fields[1].required && !fields[2].required);
        assert!(declared_fields(&json!({ "metadata": {} })).is_empty());
    }

    #[test]
    fn an_enum_is_the_pipe_spelling_and_a_scalar_is_not_one() {
        assert_eq!(
            enum_values("verify|design|build"),
            Some(vec!["verify", "design", "build"])
        );
        assert_eq!(enum_values("string"), None);
    }

    // ------------------------------------------------------------------
    // Which step
    // ------------------------------------------------------------------

    /// The refusal for a wrong step names where the packet IS, with
    /// its holder, so nobody runs `boss job get` to learn it.
    #[test]
    fn a_packet_not_at_triage_is_refused_naming_where_it_stands() {
        let p = packet(
            "backlog-item",
            vec![
                backlog_triage("completed"),
                json!({ "id": "s-build", "spec_slug": "build", "status": "ready",
                        "assignee_id": "claude@algedonic.dev", "metadata": {} }),
            ],
        );
        let err = open_step(&p, "triage").expect_err("triage is done");
        assert!(
            err.contains("0d2e1655") && err.contains("`triage` is completed"),
            "{err}"
        );
        assert!(
            err.contains("`build` (ready) held by claude@algedonic.dev"),
            "names the open step and who holds it: {err}"
        );
        // No such step at all: the kind is named, since that is the fix.
        let car = json!({ "id": "abcdef12-0000-0000-0000-000000000000", "kind": "ship-a-change",
                          "status": "open", "steps": [] });
        let err = open_step(&car, "triage").expect_err("no triage step");
        assert!(
            err.contains("ship-a-change") && err.contains("no `triage` step"),
            "{err}"
        );
    }

    /// A packet that goes round stations holds a step of one name per
    /// station (backlog c20365e4): the open one is taken wherever it
    /// sits, and two open ones are refused by id.
    #[test]
    fn same_name_selects_the_open_or_held_step() {
        let duty = |id: &str, status: &str| json!({ "id": id, "spec_slug": "belongs-here", "status": status, "metadata": {} });
        let at = |one: &str, two: &str| {
            packet(
                "ship-a-change",
                vec![duty("d-one", one), duty("d-two", two)],
            )
        };
        let second = at("completed", "ready");
        assert_eq!(
            open_step(&second, "belongs-here").expect("the second station's")["id"],
            json!("d-two")
        );
        let first = at("active", "pending");
        assert_eq!(
            open_step(&first, "belongs-here").expect("the first station's")["id"],
            json!("d-one")
        );
        let held = at("completed", "active");
        assert_eq!(
            releasable(&held, "belongs-here").expect("the held one")["id"],
            json!("d-two")
        );
        let done = at("completed", "completed");
        let err = open_step(&done, "belongs-here").expect_err("neither is open");
        assert!(err.contains("`belongs-here` is completed"), "{err}");
        let both = at("ready", "active");
        let err = open_step(&both, "belongs-here").expect_err("two are open");
        assert!(err.contains("d-one") && err.contains("d-two"), "{err}");
        let held_twice = at("active", "active");
        let err = releasable(&held_twice, "belongs-here").expect_err("two are held");
        assert!(err.contains("d-one") && err.contains("d-two"), "{err}");
    }

    #[test]
    fn standing_reads_the_open_steps_or_the_terminal() {
        let p = packet(
            "backlog-item",
            vec![
                step("triage", "completed"),
                json!({ "id": "s-r", "spec_slug": "design-review", "status": "ready",
                        "metadata": { "authority_role": "platform-admin" } }),
            ],
        );
        assert_eq!(
            standing(&p),
            "now at `design-review` (ready) held by role platform-admin (unassigned)"
        );
        let mut closed = packet("backlog-item", vec![step("triage", "completed")]);
        closed["status"] = json!("closed");
        closed["metadata"] = json!({ "outcome": "duplicate" });
        assert_eq!(standing(&closed), "closed — outcome duplicate");
        let nothing = packet("backlog-item", vec![step("triage", "pending")]);
        assert_eq!(
            standing(&nothing),
            "no step is open",
            "a step that is nobody's and not open is not 'at' anything"
        );
    }

    // ------------------------------------------------------------------
    // triage
    // ------------------------------------------------------------------

    #[test]
    fn a_triage_writes_the_declared_fields_and_only_those() {
        let w = triage_writes(
            &backlog_triage("ready"),
            "stale",
            "  re-measured: gone  ",
            None,
        )
        .expect("stale is declared");
        assert_eq!(w["disposition"], json!("stale"));
        assert_eq!(w["evidence"], json!("re-measured: gone"), "trimmed");
        assert_eq!(w.len(), 2, "no key the row did not declare: {w:?}");
    }

    /// The row decides the text field: user-feedback declares
    /// `finding`, not `evidence`, and its enum is a different set.
    #[test]
    fn the_text_field_and_the_enum_come_from_the_row_not_the_verb() {
        let w = triage_writes(&feedback_triage(), "reproduce", "seen twice", None)
            .expect("reproduce is in user-feedback's enum");
        assert_eq!(w["finding"], json!("seen twice"));
        assert!(w.get("evidence").is_none(), "{w:?}");
        // `stale` is a backlog-item route, not a user-feedback one.
        let err = triage_writes(&feedback_triage(), "stale", "x", None).expect_err("not declared");
        assert!(
            err.contains("`stale`")
                && err.contains("reproduce, design, build, duplicate, needs-info, decline"),
            "the refusal names the value and the row's whole enum: {err}"
        );
    }

    #[test]
    fn a_disposition_outside_the_enum_is_refused_naming_the_enum() {
        let err = triage_writes(&backlog_triage("ready"), "wontfix", "x", None)
            .expect_err("wontfix is not declared");
        assert!(
            err.contains("`wontfix`")
                && err.contains("[verify, design, build, duplicate, stale, decline]"),
            "{err}"
        );
    }

    #[test]
    fn blank_evidence_is_refused() {
        let err = triage_writes(&backlog_triage("ready"), "stale", "   ", None)
            .expect_err("blank evidence");
        assert!(
            err.contains("--evidence is blank") && err.contains("`evidence`"),
            "{err}"
        );
    }

    #[test]
    fn duplicate_requires_of_and_records_it_and_of_means_nothing_otherwise() {
        let err = triage_writes(&backlog_triage("ready"), "duplicate", "same as", None)
            .expect_err("no --of");
        assert!(
            err.contains("--of") && err.contains("duplicate_of"),
            "{err}"
        );
        let w = triage_writes(
            &backlog_triage("ready"),
            "duplicate",
            "same as",
            Some("236529aa-cf49-4c50-856b-889160e3d565"),
        )
        .expect("duplicate with --of");
        assert_eq!(
            w["duplicate_of"],
            json!("236529aa-cf49-4c50-856b-889160e3d565"),
            "the full id, as the one hand-written duplicate on record spells it (9e627310)"
        );
        let err = triage_writes(
            &backlog_triage("ready"),
            "stale",
            "x",
            Some("236529aa-cf49-4c50-856b-889160e3d565"),
        )
        .expect_err("--of with stale");
        assert!(err.contains("--of only accompanies `duplicate`"), "{err}");
    }

    /// A step whose row declares no `disposition`, or declares it as a
    /// bare string, cannot be completed by a verb that reads the enum
    /// — refused rather than guessed.
    #[test]
    fn a_row_without_the_fields_is_refused_naming_what_it_declares() {
        let bare = json!({ "spec_slug": "triage", "status": "ready",
                           "fields": [field("verdict", "string", true)], "metadata": {} });
        let err = triage_writes(&bare, "stale", "x", None).expect_err("no disposition");
        assert!(
            err.contains("no `disposition` field") && err.contains("verdict"),
            "{err}"
        );
        let untyped = json!({ "spec_slug": "triage", "status": "ready",
                              "fields": [field("disposition", "string", true), field("evidence", "string", true)],
                              "metadata": {} });
        let err = triage_writes(&untyped, "stale", "x", None).expect_err("not an enum");
        assert!(err.contains("not an enum"), "{err}");
        let no_text = json!({ "spec_slug": "triage", "status": "ready",
                              "fields": [field("disposition", "a|b", true)], "metadata": {} });
        let err = triage_writes(&no_text, "a", "x", None).expect_err("no text field");
        assert!(
            err.contains("evidence or finding") && err.contains("disposition"),
            "{err}"
        );
    }

    /// The view the contract is judged against is the writes laid over
    /// the step's own keys — `authority_role` and `audience` live there
    /// — while the status write carries no metadata at all, so it has
    /// nothing to drop (e39a9d2a).
    #[test]
    fn the_completion_lays_the_writes_over_the_steps_own_keys() {
        let step = backlog_triage("ready");
        let writes = triage_writes(&step, "build", "measured", None).unwrap();
        let stands = as_it_will_stand(&step, &writes);
        assert_eq!(stands["authority_role"], json!("platform-admin"));
        assert_eq!(stands["audience"]["role"], json!("platform-admin"));
        assert_eq!(stands["disposition"], json!("build"));
        assert_eq!(stands["evidence"], json!("measured"));
        assert_eq!(completed_status(), json!({ "status": "completed" }));
    }

    // ------------------------------------------------------------------
    // fold
    // ------------------------------------------------------------------

    fn design(review_status: &str, fold_status: &str, resolved: &[&str]) -> Value {
        let mut p = packet(
            "design-doc",
            vec![
                step("drafted", "completed"),
                json!({
                    "id": "s-review", "spec_slug": "review", "status": review_status,
                    "metadata": {
                        "authority_role": "platform-admin",
                        "questions": [
                            { "anchor": "order", "title": "Is the order right?", "proposal": "yes" },
                            { "anchor": "delete-bare-metal", "title": "Delete it?", "proposal": "yes" },
                        ],
                        "resolutions": resolved.iter().map(|a| json!({ "anchor": a, "decision": "yes" })).collect::<Vec<_>>(),
                    },
                }),
                json!({
                    "id": "s-fold", "spec_slug": "fold", "status": fold_status,
                    "fields": [field("fold_change", "string", true)],
                    "metadata": { "procedure": "State what CURRENT TRUTH gains" },
                }),
                json!({ "id": "s-pub", "spec_slug": "published", "status": "pending",
                        "metadata": { "outcome_kind": "completed" } }),
            ],
        );
        p["title"] = json!("Consolidation toward 1.0.0");
        p
    }

    #[test]
    fn a_fold_before_the_review_is_done_is_refused_naming_the_open_anchors() {
        let err = foldable(&design("ready", "pending", &["order"])).expect_err("review open");
        assert!(
            err.contains("review is ready")
                && err.contains("1 question(s) still open: delete-bare-metal"),
            "{err}"
        );
        assert!(
            !err.contains("order"),
            "an answered anchor is not listed: {err}"
        );
        // Answered but not completed: the step, not the anchors, is the fix.
        let err = foldable(&design(
            "active",
            "pending",
            &["order", "delete-bare-metal"],
        ))
        .expect_err("review not completed");
        assert!(
            err.contains("all answered") && err.contains("complete it"),
            "{err}"
        );
    }

    #[test]
    fn a_fold_at_its_ready_step_writes_fold_change_over_the_procedure() {
        let d = design("completed", "ready", &["order", "delete-bare-metal"]);
        let step = foldable(&d).expect("fold is ready");
        let writes = fold_writes(
            step,
            " docs/architecture-decisions.md gains a section ",
            None,
        )
        .unwrap();
        assert_eq!(
            writes["fold_change"],
            json!("docs/architecture-decisions.md gains a section")
        );
        assert_eq!(
            as_it_will_stand(step, &writes)["procedure"],
            json!("State what CURRENT TRUTH gains")
        );
        // Already folded: the refusal is the generic standing one.
        let err = foldable(&design("completed", "completed", &[])).expect_err("folded");
        assert!(err.contains("`fold` is completed"), "{err}");
    }

    #[test]
    fn a_blank_fold_change_and_a_row_without_the_field_are_refused() {
        let d = design("completed", "ready", &[]);
        let step = foldable(&d).unwrap();
        let err = fold_writes(step, " ", None).expect_err("blank");
        assert!(err.contains("--change is blank"), "{err}");
        let bare = json!({ "spec_slug": "fold", "status": "ready", "fields": [], "metadata": {} });
        let err = fold_writes(&bare, "x", None).expect_err("no fold_change");
        assert!(err.contains("no `fold_change` field"), "{err}");
    }

    /// `folded_into` arrives in a LATER design-doc version (backlog
    /// aaf85ca2), and in-flight packets stay pinned to the version they
    /// were admitted under — so this one verb has to complete a fold on
    /// a row that declares the field and on one that does not. The row
    /// decides, not the flag.
    #[test]
    fn the_fold_writes_where_it_landed_only_when_the_row_declares_it() {
        let with = json!({
            "spec_slug": "fold", "status": "ready", "metadata": {},
            "fields": [field("fold_change", "string", true),
                       field("folded_into", "string", true)],
        });
        let writes = fold_writes(
            &with,
            "a section on the VSM mapping",
            Some("  docs/architecture-decisions.md  "),
        )
        .expect("a row that declares it takes it");
        assert_eq!(
            writes["folded_into"],
            json!("docs/architecture-decisions.md")
        );

        // A row from the older version: the flag is simply not written,
        // rather than the verb refusing a packet it can still complete.
        let without = json!({
            "spec_slug": "fold", "status": "ready", "metadata": {},
            "fields": [field("fold_change", "string", true)],
        });
        let writes = fold_writes(
            &without,
            "same change",
            Some("docs/architecture-decisions.md"),
        )
        .expect("an older row still folds");
        assert!(
            !writes.contains_key("folded_into"),
            "a field the row does not declare must not be written: {writes:?}"
        );
    }

    /// "Nothing" is a legitimate fold, so the field takes `none` — but
    /// it does not take SILENCE, for the same reason --change does not.
    #[test]
    fn a_declared_folded_into_refuses_to_be_left_blank() {
        let with = json!({
            "spec_slug": "fold", "status": "ready", "metadata": {},
            "fields": [field("fold_change", "string", true),
                       field("folded_into", "string", true)],
        });
        let err = fold_writes(&with, "a real change", None).expect_err("absent");
        assert!(err.contains("--folded-into"), "{err}");
        let err = fold_writes(&with, "a real change", Some("   ")).expect_err("blank");
        assert!(err.contains("--folded-into"), "{err}");
    }

    // ------------------------------------------------------------------
    // hold / release
    // ------------------------------------------------------------------

    fn car(review_status: &str, review_md: Value) -> Value {
        json!({
            "id": "c6bd173e-3dc9-426f-8fff-866a3b2a6117",
            "kind": "ship-a-change",
            "workflow_version": 7,
            "status": "open",
            "title": "A car lands where its change goes live",
            "metadata": { "branch": "fix/held" },
            "steps": [
                step("gate", "completed"),
                json!({ "id": "s-review", "spec_slug": "review", "title": "Open for review",
                        "status": review_status, "metadata": review_md }),
                step("proven", "pending"),
            ],
        })
    }

    /// The marker in the shape every reader reads (`stranded::marked`
    /// — the conductor's `parked_ready`, the loading-dock row's
    /// `metadata_unmarked`, the yard's held lane, `boss orient`): a
    /// non-blank string on the REVIEW step. The patch is that ONE key,
    /// so the merge door leaves every other key where it was (the
    /// end-to-end test below reads that back).
    #[test]
    fn a_hold_is_the_marker_the_readers_read_and_nothing_else() {
        let md = hold_patch(&Value::Null, " waiting on a kubectl delete ");
        assert_eq!(md, json!({ "hold": "waiting on a kubectl delete" }));
        assert_eq!(
            boss_jobs::stranded::marked(&md, "hold").as_deref(),
            Some("waiting on a kubectl delete"),
            "the one reader the conductor uses must read it back"
        );
        let steps: Vec<boss_core::job::Step> = vec![serde_json::from_value(json!({
            "title": "Open for review", "spec_slug": "review", "status": "ready", "metadata": md,
        }))
        .unwrap()];
        assert_eq!(
            boss_jobs::yard::car_hold_reason(&steps).as_deref(),
            Some("waiting on a kubectl delete"),
            "and so must the yard's held lane"
        );
    }

    /// Released = the KEY REMOVED: an explicit null, which the merge
    /// door deletes. `hold: false` reads as released to `marked`
    /// but as "held, then released" to every other eye.
    #[test]
    fn a_release_deletes_the_key_rather_than_falsing_it() {
        assert_eq!(
            release_patch_body(),
            json!({ "hold": null, "operator_stop":null })
        );
    }

    #[test]
    fn a_car_past_review_or_without_one_cannot_be_held() {
        let landed = car("completed", json!({ "pr_url": "x" }));
        let err = holdable(&landed).expect_err("review done");
        assert!(
            err.contains("c6bd173e") && err.contains("review is completed"),
            "{err}"
        );
        let not_a_car = packet("backlog-item", vec![step("triage", "ready")]);
        let err = holdable(&not_a_car).expect_err("no review");
        assert!(
            err.contains("backlog-item") && err.contains("no review step"),
            "{err}"
        );
    }

    // ------------------------------------------------------------------
    // The wire, against an in-memory jobs API: a stub that serves the
    // list, the packet, and applies a step PUT the way `update_step`
    // does (PATCH over the step; `metadata` replaced wholesale), so
    // the read-back the verb insists on is a real one.
    // ------------------------------------------------------------------

    use std::sync::{Arc, Mutex};

    struct Stub {
        packets: Arc<Mutex<Vec<Value>>>,
        puts: Arc<Mutex<Vec<(String, Value)>>>,
        /// Answer every PUT 204 and store nothing — the silent no-op.
        drop_puts: Arc<std::sync::atomic::AtomicBool>,
        base: String,
    }

    struct StubProtocol {
        definition: Value,
        originals: Mutex<Vec<boss_jobs::first_record::FirstRecord>>,
    }

    fn source_review_run(id: &str) -> Value {
        json!({"id":id,"kind":"agent-run","status":"open","metadata":{"agent":"agent-reviewer"},"steps":[{
            "id":uuid::Uuid::new_v4(),"job_id":id,"spec_slug":"building",
            "title":"Building","status":"active","metadata":{}
        }]})
    }

    async fn stub(packets: Vec<Value>) -> Stub {
        // An agents registry that maps no alias: a car's builder is told
        // from its reviewer by spelling alone (backlog 8e97a4ec).
        stub_with_protocol(packets, json!({"kind":"ship-a-change","version":7,"status":"active","steps":[{"title":"review"}],"release_actor_rows":[]})).await
    }

    async fn stub_with_protocol(packets: Vec<Value>, protocol: Value) -> Stub {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let protocol = StubProtocol {
            definition: protocol,
            originals: Mutex::new(Vec::new()),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let store = Arc::new(Mutex::new(packets));
        let puts: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let drop_puts = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (s, p, d) = (store.clone(), puts.clone(), drop_puts.clone());
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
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
                let body_text = text.split("\r\n\r\n").nth(1).unwrap_or("");
                let dropping = d.load(std::sync::atomic::Ordering::SeqCst);
                let (status, body) =
                    route(&s, &p, &protocol, dropping, &method, &target, body_text);
                let resp = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });
        Stub {
            packets: store,
            puts,
            drop_puts,
            base: format!("http://{addr}"),
        }
    }

    fn stub_review_history(car: &str, packets: &[Value]) -> Vec<Value> {
        packets
            .iter()
            .filter(|packet| {
                packet["kind"] == "agent-run"
                    && (packet
                        .pointer("/metadata/review/car")
                        .and_then(Value::as_str)
                        == Some(car)
                        || (packet.pointer("/metadata/packet").and_then(Value::as_str)
                            == Some(car)
                            && packet.pointer("/metadata/step").and_then(Value::as_str)
                                == Some("review")))
            })
            .cloned()
            .collect()
    }

    fn route(
        store: &Mutex<Vec<Value>>,
        puts: &Mutex<Vec<(String, Value)>>,
        protocol: &StubProtocol,
        dropping: bool,
        method: &str,
        target: &str,
        body: &str,
    ) -> (&'static str, String) {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        if method == "GET" && path == "/api/agents" {
            return match protocol.definition.get("release_actor_rows").and_then(Value::as_array) {
                Some(rows) => ("200 OK",json!({"data":rows,"total":protocol.definition.get("release_actor_total").cloned().unwrap_or_else(||json!(rows.len()))}).to_string()),
                None => ("503 Service Unavailable","agents registry unavailable".into()),
            };
        }
        if method == "GET"
            && let Some(car) = path
                .strip_prefix("/api/jobs/")
                .and_then(|p| p.strip_suffix("/review-history"))
        {
            let rows = stub_review_history(car, &store.lock().unwrap());
            return (
                "200 OK",
                json!({"car": car, "data": rows, "total": rows.len()}).to_string(),
            );
        }
        if method == "GET" && path == "/api/workflows/ship-a-change/versions/7" {
            // A WRITER BETWEEN THE JUDGEMENT AND THE WRITE (review
            // 5d605949 R1): `concurrent_review_md` lands on the review
            // step while the bare-release authority reads the pinned
            // protocol, which is after a lift has judged the hold and
            // before it writes.
            if let Some(over) = protocol
                .definition
                .get("concurrent_review_md")
                .and_then(Value::as_object)
            {
                let mut rows = store.lock().unwrap();
                for step in rows
                    .iter_mut()
                    .filter_map(|p| p["steps"].as_array_mut())
                    .flatten()
                    .filter(|s| s["id"] == "s-review")
                {
                    for (k, v) in over {
                        step["metadata"][k] = v.clone();
                    }
                }
            }
            return ("200 OK", protocol.definition.to_string());
        }
        // This wire fixture retains originals independently of mutable packet
        // metadata, just as the real release door's reader does.
        let parts: Vec<_> = path.trim_start_matches("/api/jobs/").split('/').collect();
        if let [job, "steps", step, "records", key] = parts.as_slice()
            && method == "GET"
        {
            return match protocol.originals.lock().unwrap().iter().find(|r| {
                r.job_id.to_string() == *job && r.step_id.to_string() == *step && r.key == *key
            }) {
                Some(record) => ("200 OK", serde_json::to_string(record).unwrap()),
                None => ("404 Not Found", "no original record".into()),
            };
        }
        if let [job, "steps", step, "metadata", "records"] = parts.as_slice()
            && method == "POST"
        {
            use boss_jobs::first_record::{FirstRecord, FirstRecordResult};
            let sent: Value = serde_json::from_str(body).unwrap();
            let key = sent["key"].as_str().unwrap();
            let mut packets = store.lock().unwrap();
            let Some(building) = packets
                .iter_mut()
                .find(|p| p["id"] == *job)
                .and_then(|p| p["steps"].as_array_mut())
                .and_then(|steps| steps.iter_mut().find(|s| s["id"] == *step))
            else {
                return ("404 Not Found", "no such job step".into());
            };
            let mut originals = protocol.originals.lock().unwrap();
            let result = if let Some(original) = originals.iter().find(|r| {
                r.job_id.to_string() == *job && r.step_id.to_string() == *step && r.key == key
            }) {
                if original.matches(&sent["value"]) {
                    FirstRecordResult::Replayed(original.clone())
                } else {
                    FirstRecordResult::Conflict {
                        job_id: original.job_id,
                        step_id: original.step_id,
                        key: key.into(),
                    }
                }
            } else {
                assert_eq!(sent["expected_absence"], true);
                let stamp = boss_core::publisher::EventStamp::new(
                    "jobs",
                    boss_core::actor::ActorId::Automation("fixture".into()),
                );
                let record = FirstRecord::new(
                    serde_json::from_value(json!(job)).unwrap(),
                    serde_json::from_value(json!(step)).unwrap(),
                    key,
                    &sent["value"],
                    &stamp,
                    uuid::Uuid::new_v4(),
                );
                building["metadata"][key] = sent["value"].clone();
                originals.push(record.clone());
                FirstRecordResult::Recorded(record)
            };
            return ("200 OK", serde_json::to_string(&result).unwrap());
        }
        // THE RELEASE DOOR (`http/release.rs`, backlog ed8e5c85), faked
        // the way this stub fakes every door: the RULE is the real one,
        // `boss_jobs::car_release::judge`, asked with this stub's protocol
        // and original records, and the write goes through the merge
        // door below. The authenticated caller is this stub's one caller,
        // `named()`.
        if method == "POST"
            && let Some(jid) = path
                .strip_prefix("/api/jobs/")
                .and_then(|r| r.strip_suffix("/release"))
        {
            let (car, ask) = {
                let packets = store.lock().unwrap();
                let car = packets.iter().find(|p| p["id"] == jid).cloned();
                let ask: Option<boss_jobs::car_release::ReleaseAsk> =
                    serde_json::from_str(body).ok();
                (car, ask)
            };
            let (Some(car), Some(ask)) = (car, ask) else {
                return (
                    "422 Unprocessable Entity",
                    "no such car, or no release body".into(),
                );
            };
            let run = store
                .lock()
                .unwrap()
                .iter()
                .find(|p| p["id"] == ask.review.trim())
                .cloned()
                .unwrap_or_else(|| json!({"id": ask.review.trim(), "kind": "missing"}));
            struct Reader(Value, Vec<boss_jobs::first_record::FirstRecord>, Vec<Value>);
            #[async_trait::async_trait]
            impl boss_jobs::car_release::ExecutorRecordReader for Reader {
                async fn review_runs(&self, car: &str) -> Result<Vec<Value>> {
                    Ok(stub_review_history(car, &self.2))
                }
                // The registry this stub serves at `GET /api/agents`,
                // and the packets it holds (backlog 8e97a4ec).
                async fn release_actor_rows(&self) -> Result<Vec<Value>> {
                    self.0
                        .get("release_actor_rows")
                        .and_then(Value::as_array)
                        .cloned()
                        .context("agents registry unavailable")
                }
                async fn job_packet(&self, id: &str) -> Result<Option<Value>> {
                    Ok(self.2.iter().find(|p| p["id"] == id).cloned())
                }
                async fn protocol_version(&self, _: &str, _: i64) -> Result<Option<Value>> {
                    Ok(Some(self.0.clone()))
                }
                async fn executor_original(
                    &self,
                    job: uuid::Uuid,
                    step: uuid::Uuid,
                    key: &str,
                ) -> Result<Option<boss_jobs::first_record::FirstRecord>> {
                    Ok(self
                        .1
                        .iter()
                        .find(|r| {
                            r.job_id.to_string() == job.to_string()
                                && r.step_id.to_string() == step.to_string()
                                && r.key == key
                        })
                        .cloned())
                }
            }
            let reader = Reader(
                protocol.definition.clone(),
                protocol.originals.lock().unwrap().clone(),
                store.lock().unwrap().clone(),
            );
            let judged = boss_jobs::car_release::judge(
                &reader,
                &car,
                &run,
                &ask,
                "claude@algedonic.dev",
                "2026-10-09T14:00:00Z",
            );
            // Every read above answers at once, so one poll settles it.
            let std::task::Poll::Ready(judged) = std::pin::pin!(judged)
                .as_mut()
                .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
            else {
                return (
                    "500 Internal Server Error",
                    "the stub's judge did not settle".into(),
                );
            };
            return match judged {
                Err(why) => ("409 Conflict", why),
                Ok(granted) => {
                    let merge = format!("/api/jobs/{jid}/steps/{}/metadata", granted.step_id);
                    let wrote = route(
                        store,
                        puts,
                        protocol,
                        dropping,
                        "PATCH",
                        &merge,
                        &granted.patch.to_string(),
                    );
                    if !wrote.0.starts_with('2') {
                        return wrote;
                    }
                    (
                        "200 OK",
                        json!({"car": jid, "head": granted.head, "release": granted.record})
                            .to_string(),
                    )
                }
            };
        }
        let param = |k: &str| -> Option<String> {
            query
                .split('&')
                .find_map(|p| p.strip_prefix(&format!("{k}=")))
                .map(str::to_string)
        };
        let mut packets = store.lock().unwrap();
        // A NEW EXECUTOR ARRIVES BETWEEN A RETIREMENT'S READS AND ITS
        // FIRST WRITE (review 956f882f finding 1, Codex's deterministic
        // boundary, widened from the merge door to whichever write comes
        // first): a run opens on the item and the step is claimed again,
        // with its own run edge and resource claim. Once.
        let first_write = (method == "PATCH" && path.ends_with("/metadata"))
            || (method == "POST" && path.ends_with("/complete-if"));
        if first_write
            && protocol.definition.get("review_retire_race") == Some(&json!(true))
            && !packets.iter().any(|p| p["id"] == RACE_RUN)
        {
            packets.push(
                json!({"id": RACE_RUN, "kind": "agent-run", "status": "open",
                "metadata": {"packet": HELD_JOB, "step": "build"}, "steps": []}),
            );
            let step = &mut packets[0]["steps"][1];
            step["status"] = json!("active");
            step["assignee_id"] = json!("agent-new-worker");
            step["metadata"][boss_jobs::agent_runs::EDGE_KEY] = json!(RACE_RUN);
            step["metadata"][boss_jobs::flow_resources::TOKEN_KEY] =
                json!({"id": "bbbbbbbb-0000-4000-8000-000000000099"});
        }
        match (method, path.trim_start_matches("/api/jobs")) {
            // The step's VERSION read and its CONDITIONAL completion
            // (`http/steps.rs` `get_step_version` / `complete_step_if`),
            // faked in the server's terms: the token names the row as it
            // stands, and a completion lands only on a row still at the
            // status, holder and version it names — evidence merged (a
            // null deletes) and the status completed in one write, or
            // nothing. A recorded operation id replays its receipt.
            ("GET", rest) if rest.ends_with("/version") => {
                let mut parts = rest.trim_start_matches('/').split('/');
                let (jid, _, sid) = (
                    parts.next().unwrap_or(""),
                    parts.next(),
                    parts.next().unwrap_or(""),
                );
                match packets
                    .iter()
                    .find(|p| p["id"] == jid)
                    .and_then(|p| p["steps"].as_array())
                    .and_then(|s| s.iter().find(|s| s["id"] == sid))
                {
                    Some(step) => (
                        "200 OK",
                        json!({ "step": step, "version": stub_version(step) }).to_string(),
                    ),
                    None => ("404 Not Found", "step not found".into()),
                }
            }
            ("POST", rest) if rest.ends_with("/complete-if") => {
                let mut parts = rest.trim_start_matches('/').split('/');
                let (jid, _, sid) = (
                    parts.next().unwrap_or(""),
                    parts.next(),
                    parts.next().unwrap_or(""),
                );
                let sent: Value = serde_json::from_str(body).unwrap_or(Value::Null);
                let replayed = puts
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(p, b)| p == rest && b["operation_id"] == sent["operation_id"]);
                puts.lock().unwrap().push((rest.to_string(), sent.clone()));
                if dropping {
                    return ("500 Internal Server Error", "dropped".into());
                }
                let Some(step) = packets
                    .iter_mut()
                    .find(|p| p["id"] == jid)
                    .and_then(|p| p["steps"].as_array_mut())
                    .and_then(|s| s.iter_mut().find(|s| s["id"] == sid))
                else {
                    return ("404 Not Found", "step not found".into());
                };
                let receipt = json!({ "operation_id": sent["operation_id"], "job_id": jid,
                                      "step_id": sid, "event_id": "e-stub" });
                if matches!(step["status"].as_str(), Some("completed" | "skipped")) {
                    return if replayed {
                        (
                            "200 OK",
                            json!({"outcome": "replayed", "receipt": receipt}).to_string(),
                        )
                    } else {
                        (
                            "409 Conflict",
                            json!({"outcome": "terminal_conflict", "step_id": sid}).to_string(),
                        )
                    };
                }
                let expected = &sent["expected"];
                if expected["status"] != step["status"]
                    || expected["assignee_id"] != step["assignee_id"]
                    || expected["version"] != json!(stub_version(step))
                {
                    return (
                        "409 Conflict",
                        json!({"outcome": "precondition_failed", "step_id": sid}).to_string(),
                    );
                }
                if !step["metadata"].is_object() {
                    step["metadata"] = json!({});
                }
                if let (Some(md), Some(ev)) = (
                    step["metadata"].as_object_mut(),
                    sent["evidence"].as_object(),
                ) {
                    for (k, v) in ev {
                        if v.is_null() {
                            md.remove(k);
                        } else {
                            md.insert(k.clone(), v.clone());
                        }
                    }
                }
                step["status"] = json!("completed");
                (
                    "200 OK",
                    json!({"outcome": "completed", "receipt": receipt}).to_string(),
                )
            }
            ("GET", "") => {
                // `metadata=` is judged by the server's own wire parser
                // (`http/jobs.rs`): a non-flat document is a 400 here as
                // it is there. This stub accepted `{"also_answers":[id]}`,
                // so `boss retire` passed its gate and two reviews while
                // the live API refused every retirement (backlog
                // 559b37a4). A flat document then narrows as the server's
                // `metadata @> $doc` does, `metadata_has=` as its
                // `metadata ? $n`, and `limit`/`offset` page the rows
                // with `total` counted before the page — so a census
                // that pages can be raced (reviews 24ab880a, ac23854d).
                // `limit` is clamped to the server's 1..=1000 (or the
                // fixture's `max_limit`) and echoed as the server echoes
                // the limit APPLIED. `status` is still not applied:
                // every verb re-reads a row's status.
                let doc = match param("metadata") {
                    None => None,
                    Some(raw) => {
                        let text = percent_encoding::percent_decode_str(&raw)
                            .decode_utf8_lossy()
                            .into_owned();
                        match boss_jobs::metadata_containment::parse(&text) {
                            Ok(doc) => Some(doc),
                            Err(why) => return ("400 Bad Request", format!("metadata {why}")),
                        }
                    }
                };
                let kind = param("kind");
                let has = param("metadata_has");
                let rows: Vec<Value> = packets
                    .iter()
                    .filter(|p| kind.as_deref().is_none_or(|k| p["kind"] == k))
                    .filter(|p| {
                        has.as_deref()
                            .is_none_or(|k| p["metadata"].get(k).is_some())
                    })
                    .filter(|p| {
                        doc.as_ref()
                            .is_none_or(|d| d.iter().all(|(k, v)| p["metadata"].get(k) == Some(v)))
                    })
                    .cloned()
                    .collect();
                let total = rows.len();
                let at = |k: &str, or: usize| param(k).and_then(|v| v.parse().ok()).unwrap_or(or);
                let max = protocol
                    .definition
                    .get("max_limit")
                    .and_then(Value::as_u64)
                    .map_or(1000, |m| m as usize);
                let limit = at("limit", 100).clamp(1, max);
                let page: Vec<Value> = rows.into_iter().skip(at("offset", 0)).take(limit).collect();
                // THE FILTERED SET MOVES BETWEEN PAGES (reviews 24ab880a,
                // ac23854d): once a key-presence page has served any of
                // `leave_after_a_page`, those rows are gone from every
                // later read, and the rows `gain_also_answers_after_a_page`
                // names take an `also_answers` naming another item, as an
                // ordinary metadata merge would — so the next page's
                // offset skips the rows that moved up into their place,
                // with the same total or a different one.
                if has.is_some()
                    && let Some(gone) = protocol
                        .definition
                        .get("leave_after_a_page")
                        .and_then(Value::as_array)
                    && page.iter().any(|p| gone.contains(&p["id"]))
                {
                    packets.retain(|p| !gone.contains(&p["id"]));
                    let joining = protocol
                        .definition
                        .get("gain_also_answers_after_a_page")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    for p in packets.iter_mut().filter(|p| joining.contains(&p["id"])) {
                        p["metadata"]["also_answers"] =
                            json!(["0a1b2c3d-0000-4000-8000-00000000000e"]);
                    }
                }
                (
                    "200 OK",
                    json!({ "data": page, "total": total, "limit": limit, "offset": at("offset", 0) })
                        .to_string(),
                )
            }
            ("GET", rest) => {
                let id = rest.trim_start_matches('/');
                match packets.iter().find(|p| p["id"] == id) {
                    Some(p) => ("200 OK", p.to_string()),
                    None => ("404 Not Found", "no such job".into()),
                }
            }
            ("POST", rest) if rest.ends_with("/metadata/conditional") => {
                let jid = rest
                    .trim_end_matches("/metadata/conditional")
                    .trim_start_matches('/');
                let sent: boss_jobs::conditional_metadata::Command =
                    serde_json::from_str(body).unwrap();
                puts.lock().unwrap().push((rest.to_string(), json!(sent)));
                let Some(p) = packets.iter_mut().find(|p| p["id"] == jid) else {
                    return ("404 Not Found", "no such job".into());
                };
                if protocol.definition["concurrent_nomination"] == true {
                    p["metadata"]["step_nominations"]["other"] =
                        json!({"why": "landed concurrently"});
                }
                for (key, expected) in &sent.expected {
                    let observed = p["metadata"].get(key);
                    if observed != expected.present.then_some(&expected.value) {
                        return ("409 Conflict", "packet metadata changed".into());
                    }
                }
                for (key, value) in sent.patch {
                    p["metadata"][key] = value;
                }
                ("200 OK", json!({"job": p}).to_string())
            }
            ("PUT", rest) => {
                let mut parts = rest.trim_start_matches('/').split('/');
                let (jid, _, sid) = (
                    parts.next().unwrap_or(""),
                    parts.next(),
                    parts.next().unwrap_or(""),
                );
                let sent: Value = serde_json::from_str(body).unwrap_or(Value::Null);
                puts.lock().unwrap().push((rest.to_string(), sent.clone()));
                if dropping {
                    return ("204 No Content", String::new());
                }
                // A status write the server refuses after a merge landed
                // (review b10a6b8c F3).
                if protocol.definition.get("refuse_step_put") == Some(&json!(true)) {
                    return (
                        "503 Service Unavailable",
                        "the status write was refused".into(),
                    );
                }
                let Some(p) = packets.iter_mut().find(|p| p["id"] == jid) else {
                    return ("404 Not Found", "no such job".into());
                };
                let Some(step) = p["steps"]
                    .as_array_mut()
                    .and_then(|s| s.iter_mut().find(|s| s["id"] == sid))
                else {
                    return ("404 Not Found", "step not found".into());
                };
                if boss_jobs::human_only::declared(&step["metadata"])
                    && sent["assignee_id"] == "agent-codex"
                {
                    use boss_jobs::human_only::{NotAPerson, refusal_body};
                    let body = refusal_body(
                        sid,
                        "Build",
                        Some("platform-admin"),
                        "agent-codex",
                        &NotAPerson::MachineShaped,
                    );
                    return ("422 Unprocessable Entity", body.to_string());
                }
                // THE STEP PUT CARRIES NO METADATA — design 93d2bddb's
                // decided end state, live since Stage 2's last car
                // (e39a9d2a; pinned by
                // `a_step_put_carrying_metadata_is_refused`), judged by
                // the server's own pure rule. A terminal step whose
                // metadata the body would CHANGE answers with the
                // frozen-row rule below instead, as the server does.
                let terminal = matches!(step["status"].as_str(), Some("completed" | "skipped"));
                if boss_jobs::step_metadata_write::put_carries_metadata(&sent)
                    && !(terminal && sent.get("metadata") != Some(&step["metadata"]))
                {
                    return (
                        "409 Conflict",
                        r#"{"error":"a step PUT carries no metadata; use the merge door"}"#.into(),
                    );
                }
                // The frozen-row rule (http/steps.rs): a terminal step's
                // metadata is immutable, and saying so is the point.
                if matches!(step["status"].as_str(), Some("completed" | "skipped"))
                    && sent.get("metadata").is_some_and(|m| *m != step["metadata"])
                {
                    return ("409 Conflict", r#"{"error":"step is terminal"}"#.into());
                }
                // THE RESOURCE EXIT (http/steps.rs, backlog 7b5195ea): a
                // claimed Active step leaves Active only on a body naming
                // the claim it holds, refused in the server's own words.
                use boss_jobs::flow_resources::{EXIT_CLAIM_KEY, EXIT_REFUSAL, TOKEN_KEY};
                let leaves = sent.get("status").is_some_and(|s| *s != step["status"])
                    || sent
                        .get("assignee_id")
                        .is_some_and(|a| *a != step["assignee_id"]);
                if step["status"] == "active" && step["metadata"].get(TOKEN_KEY).is_some() && leaves
                {
                    let named = sent.get(EXIT_CLAIM_KEY).and_then(Value::as_str);
                    let held = boss_jobs::flow_resources::held_claim_id(&step["metadata"]);
                    if !(named.is_some() && named == held) {
                        return ("409 Conflict", EXIT_REFUSAL.into());
                    }
                }
                if let Some(obj) = sent.as_object() {
                    for (k, v) in obj {
                        step[k] = v.clone();
                    }
                }
                ("204 No Content", String::new())
            }
            // The step's MERGE door: one key at a time, an explicit
            // null deletes.
            ("PATCH", rest) if rest.ends_with("/metadata") && rest.contains("/steps/") => {
                let trimmed = rest.trim_end_matches("/metadata");
                let mut parts = trimmed.trim_start_matches('/').split('/');
                let (jid, _, sid) = (
                    parts.next().unwrap_or(""),
                    parts.next(),
                    parts.next().unwrap_or(""),
                );
                let sent: Value = serde_json::from_str(body).unwrap_or(Value::Null);
                puts.lock().unwrap().push((rest.to_string(), sent.clone()));
                if dropping {
                    return ("204 No Content", String::new());
                }
                let Some(p) = packets.iter_mut().find(|p| p["id"] == jid) else {
                    return ("404 Not Found", "no such job".into());
                };
                let Some(step) = p["steps"]
                    .as_array_mut()
                    .and_then(|s| s.iter_mut().find(|s| s["id"] == sid))
                else {
                    return ("404 Not Found", "step not found".into());
                };
                if !step["metadata"].is_object() {
                    step["metadata"] = json!({});
                }
                if let (Some(md), Some(obj)) = (step["metadata"].as_object_mut(), sent.as_object())
                {
                    for (k, v) in obj {
                        if v.is_null() {
                            md.remove(k);
                        } else {
                            md.insert(k.clone(), v.clone());
                        }
                    }
                }
                ("204 No Content", String::new())
            }
            // The JOB's merge door (`patch_job_metadata` in
            // http/jobs.rs): top-level keys merge, an explicit null
            // deletes, and it answers the job as it now stands.
            ("PATCH", rest) if rest.ends_with("/metadata") => {
                let jid = rest.trim_end_matches("/metadata").trim_start_matches('/');
                let sent: Value = serde_json::from_str(body).unwrap_or(Value::Null);
                puts.lock().unwrap().push((rest.to_string(), sent.clone()));
                if dropping {
                    return ("204 No Content", String::new());
                }
                let Some(p) = packets.iter_mut().find(|p| p["id"] == jid) else {
                    return ("404 Not Found", "no such job".into());
                };
                if !p["metadata"].is_object() {
                    p["metadata"] = json!({});
                }
                if let (Some(md), Some(obj)) = (p["metadata"].as_object_mut(), sent.as_object()) {
                    for (k, v) in obj {
                        if v.is_null() {
                            md.remove(k);
                        } else {
                            md.insert(k.clone(), v.clone());
                        }
                    }
                }
                if protocol.definition.get("recovery_after_mark") == Some(&json!(true))
                    && sent.get(crate::trust_boundary::KEY).is_some()
                {
                    p["metadata"]["recovered_at"] = json!("2026-11-22T03:30:00Z");
                    p["metadata"]["held_days"] = json!(7);
                }
                ("200 OK", p.to_string())
            }
            _ => ("404 Not Found", "unrouted".into()),
        }
    }

    /// The run the stub's retirement race admits (review 956f882f).
    const RACE_RUN: &str = "aaaaaaaa-0000-4000-8000-000000000099";

    /// The stub's step version: a digest of the row as it stands, so
    /// any write to the step — status, holder, a metadata key — moves it.
    fn stub_version(step: &Value) -> String {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        step.to_string().hash(&mut h);
        format!("v{:016x}", h.finish())
    }

    fn named() -> Option<identity::Caller> {
        Some(identity::Caller {
            id: "claude@algedonic.dev".into(),
            source: identity::Source::Env,
        })
    }

    #[tokio::test]
    async fn a_bare_release_refuses_every_other_actor_before_writing() {
        for actor in [
            "agent-codex",
            "automation:rule:release-a-held-car-on-its-reviewer-verdict",
        ] {
            let s = stub(vec![car(
                "ready",
                json!({"hold":"David decides", "releaser":"emp-david"}),
            )])
            .await;
            let wire = Wire::at(
                s.base.clone(),
                Some(identity::Caller {
                    id: actor.into(),
                    source: identity::Source::Env,
                }),
            )
            .unwrap();
            let before = s.packets.lock().unwrap().clone();
            let why = hold(&wire, "fix/held", None)
                .await
                .expect_err("bare release must honor the same reservation");
            assert!(why.to_string().contains("emp-david"), "{why}");
            assert!(s.puts.lock().unwrap().is_empty(), "no metadata write");
            assert_eq!(*s.packets.lock().unwrap(), before);
        }
    }

    #[tokio::test]
    async fn a_bare_release_allows_only_exact_or_registered_alias_identity() {
        let owner = json!({"id":"agent-owner","aliases":["owner@login.example"]});
        let cases = [
            ("emp-david", "emp-david", None, true),
            (
                "agent-owner",
                "owner@login.example",
                Some(json!([owner.clone()])),
                true,
            ),
            (
                "owner@login.example",
                "agent-owner",
                Some(json!([owner.clone()])),
                false,
            ),
            (
                "emp-david",
                "agent-codex",
                Some(json!([{"id":"agent-codex","aliases":["emp-david"]}])),
                false,
            ),
            (
                "agent-owner",
                "other@login.example",
                Some(json!([owner.clone(),{"id":"agent-other","aliases":["other@login.example"]}])),
                false,
            ),
            ("agent-owner", "owner@login.example", None, false),
            (
                "agent-owner",
                "owner@login.example",
                Some(json!([owner,{"id":"agent-other","aliases":["owner@login.example"]}])),
                false,
            ),
        ];
        for (reserved, actor, rows, allowed) in cases {
            let mut protocol = json!({"kind":"ship-a-change","version":7,"status":"active","steps":[{"title":"review"}]});
            if let Some(rows) = rows {
                protocol["release_actor_rows"] = rows;
            }
            let s = stub_with_protocol(
                vec![car(
                    "ready",
                    json!({"hold":"owner decides","releaser":reserved}),
                )],
                protocol,
            )
            .await;
            let wire = Wire::at(
                s.base.clone(),
                Some(identity::Caller {
                    id: actor.into(),
                    source: identity::Source::Env,
                }),
            )
            .unwrap();
            let before = s.packets.lock().unwrap().clone();
            let answer = hold(&wire, "fix/held", None).await;
            assert_eq!(answer.is_ok(), allowed, "{reserved}, {actor}: {answer:?}");
            if allowed {
                assert_eq!(s.puts.lock().unwrap().len(), 1);
            } else {
                assert!(s.puts.lock().unwrap().is_empty());
                assert_eq!(*s.packets.lock().unwrap(), before);
            }
        }
    }

    #[tokio::test]
    async fn a_bare_release_refuses_an_incomplete_alias_snapshot() {
        let protocol = json!({"kind":"ship-a-change","version":7,"status":"active","steps":[{"title":"review"}],
            "release_actor_rows":[{"id":"agent-owner","aliases":["owner@login.example"]}],"release_actor_total":2});
        let s = stub_with_protocol(
            vec![car(
                "ready",
                json!({"hold":"owner decides","releaser":"agent-owner"}),
            )],
            protocol,
        )
        .await;
        let wire = Wire::at(
            s.base.clone(),
            Some(identity::Caller {
                id: "owner@login.example".into(),
                source: identity::Source::Env,
            }),
        )
        .unwrap();
        hold(&wire, "fix/held", None)
            .await
            .expect_err("partial native aliases cannot grant");
        assert!(s.puts.lock().unwrap().is_empty());
    }

    /// The whole verb, end to end: resolves an 8-char prefix among the
    /// open packets, resolves `--of` to the full id, PUTs the
    /// completion, reads the packet back and confirms it.
    #[tokio::test]
    async fn triage_completes_the_step_and_records_the_resolved_original() {
        let original = json!({
            "id": "236529aa-cf49-4c50-856b-889160e3d565", "kind": "backlog-item", "status": "open",
            "title": "the original", "metadata": {}, "steps": [step("triage", "ready")],
        });
        let s = stub(vec![
            packet(
                "backlog-item",
                vec![step("filed", "completed"), backlog_triage("ready")],
            ),
            original,
        ])
        .await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        triage(
            &wire,
            "0d2e1655",
            "duplicate",
            "same defect, older packet",
            Some("236529aa"),
            TriageLabels::default(),
        )
        .await
        .expect("completes");
        let puts = s.puts.lock().unwrap();
        // TWO writes (e39a9d2a): the evidence to the merge door, then
        // the status alone — the stub refuses a PUT carrying metadata.
        assert_eq!(puts.len(), 2, "one merge, then one status PUT: {puts:?}");
        let step_path =
            "/0d2e1655-02c0-47d1-942a-5c8ae661f27f/steps/11111111-1111-1111-1111-111111111111";
        let (path, merged) = &puts[0];
        assert_eq!(path, &format!("{step_path}/metadata"), "the merge first");
        assert_eq!(merged["disposition"], json!("duplicate"));
        assert_eq!(merged["evidence"], json!("same defect, older packet"));
        assert_eq!(
            merged["duplicate_of"],
            json!("236529aa-cf49-4c50-856b-889160e3d565"),
            "the full id, resolved — never the eight characters typed"
        );
        assert!(
            merged.get("authority_role").is_none(),
            "only the writes travel; the stored keys stay where they are: {merged}"
        );
        assert_eq!(
            puts[1],
            (step_path.to_string(), json!({ "status": "completed" }))
        );
        drop(puts);
        let after = s.packets.lock().unwrap();
        let triaged = &after[0]["steps"][1];
        assert_eq!(triaged["status"], "completed");
        assert_eq!(
            triaged["metadata"]["authority_role"],
            json!("platform-admin"),
            "the stored key survives, as read back"
        );
    }

    #[test]
    fn triage_accepts_a_company_outcome_option() {
        use clap::Parser;

        let cmd = crate::Cli::try_parse_from([
            "boss",
            "triage",
            "0d2e1655",
            "build",
            "--evidence",
            "holds on main",
            "--company-outcome",
            "public-front-door",
        ]);
        if let Err(error) = cmd {
            panic!("{error}");
        }
    }

    #[tokio::test]
    async fn triage_records_an_explicit_company_outcome_before_routing() {
        for slug in ["public-front-door", boss_jobs::COMPANY_OUTCOME_UPKEEP] {
            let mut item = packet("backlog-item", vec![backlog_triage("ready")]);
            item["metadata"]["keep"] = json!("stored");
            let s = stub(vec![item]).await;
            let wire = Wire::at(s.base.clone(), named()).unwrap();
            triage_with(
                &wire,
                "0d2e1655",
                "build",
                "holds on main",
                None,
                TriageLabels {
                    company_outcome: Some(slug),
                    ..Default::default()
                },
                || Ok(vec![]),
            )
            .await
            .unwrap();

            let puts = s.puts.lock().unwrap();
            assert_eq!(puts.len(), 3);
            assert_eq!(puts[0].0, "/0d2e1655-02c0-47d1-942a-5c8ae661f27f/metadata");
            assert_eq!(puts[0].1, json!({ "company_outcome": slug }));
            assert_eq!(puts[2].1, json!({ "status": "completed" }));
            let after = s.packets.lock().unwrap();
            assert_eq!(after[0]["metadata"]["company_outcome"], slug);
            assert_eq!(after[0]["metadata"]["keep"], "stored");
        }
    }

    #[tokio::test]
    async fn triage_without_a_company_outcome_keeps_the_recorded_classification() {
        let mut item = packet("backlog-item", vec![backlog_triage("ready")]);
        item["metadata"]["company_outcome"] = json!("product-owns-catalog");
        let s = stub(vec![item]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        triage_with(
            &wire,
            "0d2e1655",
            "build",
            "holds on main",
            None,
            TriageLabels::default(),
            || Ok(vec![]),
        )
        .await
        .unwrap();

        assert_eq!(s.puts.lock().unwrap().len(), 2);
        assert_eq!(
            s.packets.lock().unwrap()[0]["metadata"]["company_outcome"],
            "product-owns-catalog"
        );
    }

    #[tokio::test]
    async fn triage_refuses_unknown_outcomes_and_other_packet_kinds_before_writes() {
        for (kind, slug, expected) in [
            (
                "backlog-item",
                "invented-outcome",
                "unknown company outcome",
            ),
            ("user-feedback", "public-front-door", "is for backlog items"),
        ] {
            let s = stub(vec![packet(kind, vec![backlog_triage("ready")])]).await;
            let wire = Wire::at(s.base.clone(), named()).unwrap();
            let err = triage(
                &wire,
                "0d2e1655",
                "build",
                "holds on main",
                None,
                TriageLabels {
                    company_outcome: Some(slug),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
            assert!(err.to_string().contains(expected), "{err:#}");
            assert!(s.puts.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn triage_does_not_route_an_outcome_the_packet_fails_to_reflect() {
        let s = stub(vec![packet("backlog-item", vec![backlog_triage("ready")])]).await;
        s.drop_puts.store(true, std::sync::atomic::Ordering::SeqCst);
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let err = triage_with(
            &wire,
            "0d2e1655",
            "build",
            "holds on main",
            None,
            TriageLabels {
                company_outcome: Some("public-front-door"),
                ..Default::default()
            },
            || Ok(vec![]),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("triage completion was not sent"));
        assert_eq!(s.puts.lock().unwrap().len(), 1);
        assert_eq!(s.packets.lock().unwrap()[0]["steps"][0]["status"], "ready");
    }

    #[tokio::test]
    async fn an_unexpired_recovery_hold_refuses_stale_before_any_write() {
        let mut held = packet(
            "backlog-item",
            vec![step("filed", "completed"), backlog_triage("ready")],
        );
        held["metadata"] = json!({
            "recovered_at": "2026-11-22T03:30:00.881332489Z",
            "held_days": 7,
            "recovery": "RECOVERED; the declared recovery window has not elapsed"
        });
        let s = stub(vec![held]).await;
        let mut wire = Wire::at(s.base.clone(), named()).unwrap();
        wire.hold_now = || {
            Some(
                chrono::DateTime::parse_from_rfc3339("2026-11-23T00:00:00Z")
                    .unwrap()
                    .into(),
            )
        };
        let before = s.packets.lock().unwrap().clone();
        let result = triage(
            &wire,
            "0d2e1655",
            "stale",
            "actor is moving again",
            None,
            TriageLabels::default(),
        )
        .await;
        assert!(result.is_err(), "recovery is not hold expiry: {result:?}");
        assert!(
            s.puts.lock().unwrap().is_empty(),
            "a refusal writes no evidence or status"
        );
        assert_eq!(*s.packets.lock().unwrap(), before);
    }

    #[tokio::test]
    async fn a_recovery_hold_blocks_generic_measure_on_unknown_or_unexpired_time() {
        for unavailable in [false, true] {
            let mut measure = backlog_triage("active");
            measure["spec_slug"] = json!("measure");
            let mut held = packet("backlog-item", vec![measure]);
            held["metadata"] = json!({"recovered_at":"2026-11-22T03:30:00Z","held_days":7});
            let s = stub(vec![held]).await;
            let mut wire = Wire::at(s.base.clone(), named()).unwrap();
            wire.hold_now = if unavailable {
                || None
            } else {
                || {
                    Some(
                        chrono::DateTime::parse_from_rfc3339("2026-11-23T00:00:00Z")
                            .unwrap()
                            .into(),
                    )
                }
            };
            let before = s.packets.lock().unwrap().clone();
            let result = complete(
                &wire,
                "0d2e1655",
                "measure",
                &given(&[("disposition", "stale"), ("evidence", "it is clear")]),
            )
            .await;
            assert!(result.is_err(), "unknown={unavailable}: {result:?}");
            assert!(s.puts.lock().unwrap().is_empty());
            assert_eq!(*s.packets.lock().unwrap(), before);
        }
    }

    #[tokio::test]
    async fn a_recovery_hold_refusal_precedes_even_a_trust_boundary_mark() {
        let mut held = packet("backlog-item", vec![backlog_triage("ready")]);
        held["metadata"] = json!({"recovered_at":"unread","held_days":7});
        let s = stub(vec![held]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let mark = crate::trust_boundary::Mark {
            area: Some("mutating-verb".into()),
            reason: Some("a mark must not land".into()),
        };
        let before = s.packets.lock().unwrap().clone();
        assert!(
            triage_with(
                &wire,
                "0d2e1655",
                "stale",
                "clear",
                None,
                TriageLabels {
                    mark: Some(&mark),
                    ..Default::default()
                },
                || Ok(vec![])
            )
            .await
            .is_err()
        );
        assert!(s.puts.lock().unwrap().is_empty());
        assert_eq!(*s.packets.lock().unwrap(), before);
    }

    #[tokio::test]
    async fn a_recovery_hold_expiry_legacy_notes_and_relapse_allow_the_ordinary_stale_route() {
        for metadata in [
            Value::Null,
            json!({"recovered_at":"2026-11-22T03:30:00.881332489Z","held_days":7}),
            json!({"recovered_at":"historical note","held_days":null}),
            json!({"recovered_at":null,"held_days":null}),
            json!({"recovered_at":"2026-11-22T03:30:00Z","held_days":null,"hold_ended":"build is active"}),
        ] {
            let mut held = packet("backlog-item", vec![backlog_triage("ready")]);
            held["metadata"] = metadata.clone();
            let s = stub(vec![held]).await;
            let mut wire = Wire::at(s.base.clone(), named()).unwrap();
            wire.hold_now = || {
                Some(
                    chrono::DateTime::parse_from_rfc3339("2026-11-29T03:30:00.881332489Z")
                        .unwrap()
                        .into(),
                )
            };
            triage(
                &wire,
                "0d2e1655",
                "stale",
                "the relevant condition no longer holds",
                None,
                TriageLabels::default(),
            )
            .await
            .unwrap();
            assert_eq!(s.puts.lock().unwrap().len(), 2, "{metadata}");
        }
    }

    #[tokio::test]
    async fn unread_packet_metadata_refuses_stale_before_any_write() {
        for metadata in [None, Some(json!("unread metadata")), Some(json!([]))] {
            let mut unread = packet("backlog-item", vec![backlog_triage("ready")]);
            unread.as_object_mut().unwrap().remove("metadata");
            if let Some(metadata) = metadata {
                unread["metadata"] = metadata;
            }
            let s = stub(vec![unread]).await;
            let wire = Wire::at(s.base.clone(), named()).unwrap();
            let before = s.packets.lock().unwrap().clone();
            let error = triage(
                &wire,
                "0d2e1655",
                "stale",
                "clear",
                None,
                TriageLabels::default(),
            )
            .await
            .expect_err("unread metadata is not observed absence");
            assert!(format!("{error:#}").contains("recovery hold"));
            assert!(s.puts.lock().unwrap().is_empty());
            assert_eq!(*s.packets.lock().unwrap(), before);
        }
    }

    #[tokio::test]
    async fn a_recovery_hold_does_not_prevent_an_explicit_route_to_real_work() {
        let mut held = packet("backlog-item", vec![backlog_triage("ready")]);
        held["metadata"] = json!({"recovered_at":"2026-11-22T03:30:00Z","held_days":7});
        let s = stub(vec![held]).await;
        let mut wire = Wire::at(s.base.clone(), named()).unwrap();
        wire.hold_now = || {
            Some(
                chrono::DateTime::parse_from_rfc3339("2026-11-23T00:00:00Z")
                    .unwrap()
                    .into(),
            )
        };
        triage_with(
            &wire,
            "0d2e1655",
            "build",
            "real work remains",
            None,
            TriageLabels::default(),
            || Ok(vec![]),
        )
        .await
        .unwrap();
        assert_eq!(s.puts.lock().unwrap().len(), 2);
        assert_eq!(
            s.packets.lock().unwrap()[0]["metadata"]["held_days"],
            7,
            "only the native lifecycle ends the hold"
        );
    }

    #[tokio::test]
    async fn a_recovery_hold_arriving_after_a_mark_names_the_partial_write() {
        let s = stub_with_protocol(
            vec![packet("backlog-item", vec![backlog_triage("ready")])],
            json!({"recovery_after_mark":true}),
        )
        .await;
        let mut wire = Wire::at(s.base.clone(), named()).unwrap();
        wire.hold_now = || {
            Some(
                chrono::DateTime::parse_from_rfc3339("2026-11-23T00:00:00Z")
                    .unwrap()
                    .into(),
            )
        };
        let mark = crate::trust_boundary::Mark {
            area: Some("mutating-verb".into()),
            reason: Some("a retained mark".into()),
        };
        let error = triage_with(
            &wire,
            "0d2e1655",
            "stale",
            "clear",
            None,
            TriageLabels {
                mark: Some(&mark),
                ..Default::default()
            },
            || Ok(vec![]),
        )
        .await
        .unwrap_err();
        assert_eq!(
            s.puts.lock().unwrap().len(),
            1,
            "only the earlier mark landed"
        );
        assert_eq!(s.packets.lock().unwrap()[0]["steps"][0]["status"], "ready");
        assert!(
            format!("{error:#}").contains("observed packet still carried trust_boundary"),
            "the refusal must name the retained mark: {error:#}"
        );
    }

    /// THE TRIAGER MARKS A TRUST-BOUNDARY ITEM (backlog 486dde37). The
    /// mark goes onto the packet through the job's merge door BEFORE the
    /// step completes — the route is the last write, as it always was —
    /// and is read back with the completion. A refused route writes no
    /// mark either.
    #[tokio::test]
    async fn triage_marks_a_trust_boundary_item_before_it_routes_it() {
        let s = stub(vec![packet(
            "backlog-item",
            vec![step("filed", "completed"), backlog_triage("ready")],
        )])
        .await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let mark = crate::trust_boundary::Mark {
            area: Some("credentials".into()),
            reason: Some("reads the broker's Secret".into()),
        };
        let err = triage(
            &wire,
            "0d2e1655",
            "wontfix",
            "x",
            None,
            TriageLabels {
                mark: Some(&mark),
                ..Default::default()
            },
        )
        .await
        .expect_err("a refused route");
        assert!(err.to_string().contains("wontfix"), "{err}");
        assert!(s.puts.lock().unwrap().is_empty(), "no mark without a route");

        triage(
            &wire,
            "0d2e1655",
            "build",
            "holds on main",
            None,
            TriageLabels {
                mark: Some(&mark),
                ..Default::default()
            },
        )
        .await
        .expect("routes and marks");
        let puts = s.puts.lock().unwrap().clone();
        assert_eq!(
            puts[0],
            (
                "/0d2e1655-02c0-47d1-942a-5c8ae661f27f/metadata".to_string(),
                json!({ "trust_boundary": mark.value() })
            ),
            "the mark first, on the packet: {puts:?}"
        );
        assert_eq!(puts.len(), 3, "the mark, the merge, the status: {puts:?}");
        let after = s.packets.lock().unwrap();
        assert_eq!(
            crate::trust_boundary::declared(&after[0]),
            Some(mark),
            "read back off the packet"
        );
        assert_eq!(after[0]["steps"][1]["status"], "completed");
    }

    /// The live list, read from the tree by the manifest's path — not
    /// `git rev-parse`, which the gate's uid may be refused on a tree it
    /// does not own.
    fn areas() -> Vec<crate::trust_boundary::Area> {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        crate::trust_boundary::read_areas(&root).expect("the trust-area list reads")
    }

    /// `boss mark` (backlog b9352041): an item ALREADY TRIAGED is marked
    /// through the job's merge door, validated against the list, and the
    /// mark is read back. It touches no step — the triage stays
    /// completed and the build stays where it was. This is the pin that
    /// `boss job patch` is not the only writer of the key: until this
    /// verb, it was, and it writes whatever it is given.
    #[tokio::test]
    async fn mark_writes_the_key_through_the_job_merge_door_and_touches_no_step() {
        let s = stub(vec![packet(
            "backlog-item",
            vec![backlog_triage("completed"), step("build", "active")],
        )])
        .await;
        let steps_before = s.packets.lock().unwrap()[0]["steps"].clone();
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        mark_trust_boundary(
            &wire,
            "0d2e1655",
            &areas(),
            "gateway-route",
            "trusts x-boss-user from the LAN",
        )
        .await
        .expect("marks");
        let puts = s.puts.lock().unwrap().clone();
        assert_eq!(
            puts,
            vec![(
                "/0d2e1655-02c0-47d1-942a-5c8ae661f27f/metadata".to_string(),
                json!({ crate::trust_boundary::KEY: {
                    "area": "gateway-route", "reason": "trusts x-boss-user from the LAN" } })
            )],
            "one write, to the job's merge door, carrying the key"
        );
        let after = s.packets.lock().unwrap();
        assert_eq!(
            crate::trust_boundary::declared(&after[0]),
            Some(crate::trust_boundary::Mark {
                area: Some("gateway-route".into()),
                reason: Some("trusts x-boss-user from the LAN".into()),
            })
        );
        assert_eq!(after[0]["steps"], steps_before, "no step was touched");
    }

    /// An unlisted area, a blank reason and an unnamed actor are each
    /// refused before anything reaches the socket, and the area refusal
    /// names the list.
    #[tokio::test]
    async fn every_mark_refusal_happens_before_any_write() {
        let s = stub(vec![packet(
            "backlog-item",
            vec![backlog_triage("completed"), step("build", "active")],
        )])
        .await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let err = mark_trust_boundary(&wire, "0d2e1655", &areas(), "secrets", "x")
            .await
            .expect_err("unlisted");
        let err = err.to_string();
        assert!(
            err.contains("secrets")
                && err.contains(crate::trust_boundary::REGISTRY)
                && err.contains("credentials"),
            "names the list: {err}"
        );
        let err = mark_trust_boundary(&wire, "0d2e1655", &areas(), "policy", "  ")
            .await
            .expect_err("blank");
        assert!(err.to_string().contains("--trust-reason"), "{err}");
        let unnamed = Wire::at(s.base.clone(), None).unwrap();
        let err = mark_trust_boundary(&unnamed, "0d2e1655", &areas(), "policy", "grants")
            .await
            .expect_err("unnamed");
        assert!(format!("{err:#}").contains(identity::ACTOR_ENV), "{err:#}");
        assert!(s.puts.lock().unwrap().is_empty(), "nothing was written");
    }

    /// IDEMPOTENT over a hand mark: the three items the coordinator
    /// marked through `boss job patch` on 2026-09-28 (b8e75382,
    /// 6c9183de, 2710c8fc) carry `marked_at`/`marked_by`/`note` beside
    /// the area. `boss mark` in the same area says so and writes
    /// nothing — it does not clobber the note that explains the mark.
    #[tokio::test]
    async fn mark_on_an_item_already_marked_in_that_area_writes_nothing() {
        let mut p = packet(
            "backlog-item",
            vec![backlog_triage("completed"), step("build", "ready")],
        );
        p["metadata"][crate::trust_boundary::KEY] = json!({
            "area": "policy",
            "marked_at": "2026-09-28T04:59:58Z",
            "marked_by": "agent-claude",
            "note": "marked through boss job patch because the validated mark door (b9352041) is not built yet",
            "reason": "Policy authority is not bounded",
        });
        let s = stub(vec![p.clone()]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        mark_trust_boundary(&wire, "0d2e1655", &areas(), "policy", "again")
            .await
            .expect("already marked is not an error");
        assert!(s.puts.lock().unwrap().is_empty(), "nothing written");
        assert_eq!(s.packets.lock().unwrap()[0], p, "the hand mark stands");
    }

    /// A 2xx that did not land the mark is a failure, not "marked".
    #[tokio::test]
    async fn a_mark_the_packet_does_not_reflect_is_a_failure() {
        let s = stub(vec![packet(
            "backlog-item",
            vec![backlog_triage("completed")],
        )])
        .await;
        s.drop_puts.store(true, std::sync::atomic::Ordering::SeqCst);
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let err = mark_trust_boundary(&wire, "0d2e1655", &areas(), "publish", "mirrors")
            .await
            .expect_err("a dropped write must not read as marked");
        assert!(err.to_string().contains("does not hold"), "{err}");
    }

    /// The refusals happen BEFORE the write: a wrong disposition, a
    /// packet not at triage, and an unnamed actor each leave the stub
    /// with no PUT at all.
    #[tokio::test]
    async fn every_triage_refusal_happens_before_any_write() {
        let s = stub(vec![packet(
            "backlog-item",
            vec![step("filed", "completed"), backlog_triage("ready")],
        )])
        .await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let err = triage(
            &wire,
            "0d2e1655",
            "wontfix",
            "x",
            None,
            TriageLabels::default(),
        )
        .await
        .expect_err("wontfix");
        assert!(
            err.to_string()
                .contains("[verify, design, build, duplicate, stale, decline]"),
            "{err}"
        );
        let err = triage(
            &wire,
            "0d2e1655",
            "duplicate",
            "x",
            None,
            TriageLabels::default(),
        )
        .await
        .expect_err("no --of");
        assert!(err.to_string().contains("--of"), "{err}");
        let err = triage(
            &wire,
            "0d2e1655",
            "duplicate",
            "x",
            Some("ffffffff-0000-0000-0000-000000000000"),
            TriageLabels::default(),
        )
        .await
        .expect_err("--of names nothing");
        assert!(err.to_string().contains("--of ffffffff"), "{err}");
        // Backlog 5083d6f5: a write nobody named does not go out.
        let unnamed = Wire::at(s.base.clone(), None).unwrap();
        let err = triage(
            &unnamed,
            "0d2e1655",
            "stale",
            "gone",
            None,
            TriageLabels::default(),
        )
        .await
        .expect_err("unnamed");
        assert!(err.to_string().contains(identity::ACTOR_ENV), "{err}");
        assert!(
            s.puts.lock().unwrap().is_empty(),
            "no refusal reached the socket"
        );
        // And the one that is not a refusal: already triaged.
        s.packets.lock().unwrap()[0]["steps"][1]["status"] = json!("completed");
        let err = triage(
            &wire,
            "0d2e1655",
            "stale",
            "gone",
            None,
            TriageLabels::default(),
        )
        .await
        .expect_err("done");
        assert!(err.to_string().contains("`triage` is completed"), "{err}");
        assert!(s.puts.lock().unwrap().is_empty());
    }

    /// THE OFFER NEVER SKIPS IN SILENCE (backlog a693cf9d). Run from an
    /// analyst's scratchpad, the offer used to print one stderr line
    /// AFTER the triage had completed and routed an item unmarked. A
    /// `build` or `design` route on an unmarked item now reads the list
    /// FIRST, and a list it cannot read refuses the verb before any write
    /// — the step stays open, so the triager can mark it and route again.
    #[tokio::test]
    async fn a_route_whose_trust_areas_cannot_be_read_refuses_before_any_write() {
        let s = stub(vec![packet(
            "backlog-item",
            vec![step("filed", "completed"), backlog_triage("ready")],
        )])
        .await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        for route in ["build", "design"] {
            let err = triage_with(
                &wire,
                "0d2e1655",
                route,
                "holds",
                None,
                TriageLabels::default(),
                || Err(anyhow!("no list: looked in the cwd, BOSS_TREE")),
            )
            .await
            .expect_err("no list, no route");
            let err = format!("{err:#}");
            assert!(
                err.contains("no list: looked in the cwd, BOSS_TREE")
                    && err.contains(crate::trust_boundary::REGISTRY)
                    && err.contains("nothing was written"),
                "the refusal carries where it looked and says the step is untouched: {err}"
            );
        }
        assert!(s.puts.lock().unwrap().is_empty(), "no write went out");
        assert_eq!(s.packets.lock().unwrap()[0]["steps"][1]["status"], "ready");
    }

    /// The list is read only where the offer would be made: a route that
    /// opens no build, and an item someone already marked, never ask.
    #[tokio::test]
    async fn only_an_unmarked_build_or_design_route_needs_the_list() {
        let unreadable =
            || -> Result<Vec<crate::trust_boundary::Area>> { Err(anyhow!("no list anywhere")) };
        let s = stub(vec![packet(
            "backlog-item",
            vec![step("filed", "completed"), backlog_triage("ready")],
        )])
        .await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        triage_with(
            &wire,
            "0d2e1655",
            "stale",
            "gone",
            None,
            TriageLabels::default(),
            unreadable,
        )
        .await
        .expect("a stale route offers nothing, so it needs no list");

        let s = stub(vec![packet(
            "backlog-item",
            vec![step("filed", "completed"), backlog_triage("ready")],
        )])
        .await;
        s.packets.lock().unwrap()[0]["metadata"][crate::trust_boundary::KEY] =
            json!({ "area": "credentials", "reason": "marked by hand" });
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        triage_with(
            &wire,
            "0d2e1655",
            "build",
            "holds",
            None,
            TriageLabels::default(),
            unreadable,
        )
        .await
        .expect("an item already marked is offered nothing");
    }

    /// And where the list IS read, the route goes through: the areas
    /// were in hand before the first write.
    #[tokio::test]
    async fn an_unmarked_build_route_reads_the_list_and_routes() {
        let s = stub(vec![packet(
            "backlog-item",
            vec![step("filed", "completed"), backlog_triage("ready")],
        )])
        .await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        triage_with(
            &wire,
            "0d2e1655",
            "build",
            "holds",
            None,
            TriageLabels::default(),
            || Ok(areas()),
        )
        .await
        .expect("routes");
        assert_eq!(s.puts.lock().unwrap().len(), 2, "the merge, the status");
        assert_eq!(
            s.packets.lock().unwrap()[0]["steps"][1]["status"],
            "completed"
        );
    }

    /// A 204 that changed nothing is a failure, not "triaged". The stub
    /// here answers the PUT and stores nothing — the write-once class
    /// `boss job patch` was built to catch (a07cfddd), and the class
    /// three "repaired" receipts fell into (09576fab).
    #[tokio::test]
    async fn a_put_the_packet_does_not_reflect_is_a_failure() {
        let s = stub(vec![packet("backlog-item", vec![backlog_triage("ready")])]).await;
        s.drop_puts.store(true, std::sync::atomic::Ordering::SeqCst);
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let err = triage(
            &wire,
            "0d2e1655",
            "stale",
            "gone",
            None,
            TriageLabels::default(),
        )
        .await
        .expect_err("a dropped write must not read as triaged");
        assert!(
            err.to_string().contains("reads back as ready"),
            "the failure names what the step holds instead: {err}"
        );
        assert_eq!(
            s.puts.lock().unwrap().len(),
            2,
            "the merge and the PUT were sent, and answered"
        );
    }

    #[tokio::test]
    async fn fold_completes_the_ready_fold_and_prints_the_terminal() {
        let s = stub(vec![design(
            "completed",
            "ready",
            &["order", "delete-bare-metal"],
        )])
        .await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        fold(
            &wire,
            "0d2e1655",
            "architecture-decisions.md gains a section",
            None,
        )
        .await
        .expect("folds");
        let puts = s.puts.lock().unwrap();
        assert_eq!(puts.len(), 2, "one merge, then one status PUT: {puts:?}");
        assert!(puts[0].0.ends_with("/steps/s-fold/metadata"), "{puts:?}");
        assert_eq!(
            puts[0].1,
            json!({ "fold_change": "architecture-decisions.md gains a section" })
        );
        assert_eq!(puts[1].1, json!({ "status": "completed" }));
        drop(puts);
        let after = s.packets.lock().unwrap();
        let fold = &after[0]["steps"][2];
        assert_eq!(fold["status"], "completed");
        assert_eq!(
            fold["metadata"]["procedure"],
            json!("State what CURRENT TRUTH gains"),
            "the stored procedure survives the completion"
        );
    }

    #[tokio::test]
    async fn fold_refuses_an_undecided_review_before_any_write() {
        let s = stub(vec![design("ready", "pending", &[])]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let err = fold(&wire, "0d2e1655", "x", None)
            .await
            .expect_err("review open");
        assert!(
            err.to_string().contains("order, delete-bare-metal"),
            "{err}"
        );
        assert!(s.puts.lock().unwrap().is_empty());
        // Not a design-doc at all: the kind filter finds nothing.
        let s = stub(vec![packet("backlog-item", vec![step("triage", "ready")])]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let err = fold(&wire, "0d2e1655", "x", None)
            .await
            .expect_err("not a design");
        assert!(err.to_string().contains("no job matches"), "{err}");
    }

    /// Hold by branch, release by id prefix — `boss prove`'s resolver
    /// — and the review step reads back held, then not.
    #[tokio::test]
    async fn review_then_release_records_the_verdict_and_the_head_it_read() {
        use crate::review_verdict::{ReviewSourceRepo, record_in, release};
        const RUN: &str = "5eed5eed-0000-4000-8000-000000000000";
        const BUILDER: &str = "b0b0b0b0-0000-4000-8000-000000000000";
        let source = ReviewSourceRepo::new();
        let (h1, h2, main) = (
            source.head.as_str(),
            source.moved.as_str(),
            source.main.as_str(),
        );
        let mut held = car(
            "ready",
            json!({ "hold": "area policy", boss_jobs::car::HOLD_SHA: h1 }),
        );
        held["metadata"]["agent_run"] = json!(BUILDER);
        let reviewer = source_review_run(RUN);
        let builder = json!({"id": BUILDER, "kind": "agent-run", "status": "open",
                             "metadata": {"agent": "agent-builder"}});
        let s = stub(vec![held, reviewer, builder]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let forge = |head: &str| {
            let head = head.to_string();
            let main = main.to_string();
            move |r: &str| -> Result<String> {
                Ok(if r == "refs/heads/main" { &main } else { &head }.to_string())
            }
        };

        // No run in the shell, the builder's own run, a verdict off the
        // list: each refused before anything is written.
        for (run, verdict, want) in [
            (None, "release", "BOSS_AGENT_RUN"),
            (Some(BUILDER), "release", "built car"),
            (Some(RUN), "lgtm", "one of release | changes"),
        ] {
            let err = record_in(
                source.path(),
                &wire,
                "fix/held",
                verdict,
                "",
                run,
                forge(h1),
            )
            .await
            .expect_err(want);
            assert!(err.to_string().contains(want), "{want} in {err}");
        }
        assert!(s.puts.lock().unwrap().is_empty());

        // A release with no review recorded yet is refused.
        let err = release(&wire, "fix/held", RUN, &Releaser::default(), forge(h1))
            .await
            .expect_err("no verdict yet");
        assert!(
            err.to_string().contains("records no review verdict"),
            "{err}"
        );

        record_in(
            source.path(),
            &wire,
            "fix/held",
            "release",
            "no findings",
            Some(RUN),
            forge(h1),
        )
        .await
        .expect("the reviewer records RELEASE at H1");
        // The head moved to H2 after the review: no release of H2.
        let err = release(&wire, "fix/held", RUN, &Releaser::default(), forge(h2))
            .await
            .expect_err("reviewed H1, head is H2");
        assert!(
            err.to_string().contains(&format!("reviewed {}", &h1[..8])),
            "{err}"
        );
        assert!(
            boss_jobs::stranded::marked(
                &s.packets.lock().unwrap()[0]["steps"][1]["metadata"],
                "hold"
            )
            .is_some(),
            "a refused release leaves the hold on"
        );

        release(&wire, "fix/held", RUN, &Releaser::default(), forge(h1))
            .await
            .expect("released on the verdict at the head it read");
        let md = s.packets.lock().unwrap()[0]["steps"][1]["metadata"].clone();
        assert!(md.get("hold").is_none(), "{md}");
        let rec = &md[boss_jobs::car::RELEASE];
        assert_eq!(rec["sha"], json!(h1));
        assert_eq!(rec["review"], json!(RUN));
        assert_eq!(rec["verdict"], json!("release"));
        assert_eq!(rec["by"], json!("claude@algedonic.dev"));
        assert_eq!(rec["main_sha"], json!(main));
        assert_eq!(
            md[boss_jobs::car::HOLD_SHA],
            json!(h1),
            "the judged head stays"
        );
    }

    /// CAR 3 (backlog b7b02024, design b08725c2 row A): both release
    /// forms refuse the run that gated the car — the review release even
    /// on a verdict another run recorded, the bare release of any hold —
    /// before anything is written, and the hold stays on. Any other run
    /// releases, and the record names the run that did.
    #[tokio::test]
    async fn the_run_that_gated_a_held_car_releases_it_by_neither_form() {
        use crate::review_verdict::{ReviewSourceRepo, record_in, release};
        const RUN: &str = "5eed5eed-0000-4000-8000-000000000000";
        const BUILDER: &str = "b0b0b0b0-0000-4000-8000-000000000000";
        let source = ReviewSourceRepo::new();
        let mut held = car(
            "ready",
            json!({ "hold": "area policy", boss_jobs::car::HOLD_SHA: source.head }),
        );
        held["metadata"]["agent_run"] = json!(BUILDER);
        held["metadata"]["built_by"] = json!("builder@login.example");
        let reviewer = source_review_run(RUN);
        let s = stub(vec![held, reviewer]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let forge = |r: &str| source.forge(r);
        record_in(
            source.path(),
            &wire,
            "fix/held",
            "release",
            "",
            Some(RUN),
            forge,
        )
        .await
        .expect("the reviewer records RELEASE at H1");
        let writes = s.puts.lock().unwrap().len();

        let builder = Releaser {
            run: Some(BUILDER.into()),
            ..Releaser::default()
        };
        let err = release(&wire, "fix/held", RUN, &builder, forge)
            .await
            .expect_err("the builder releasing on another run's verdict");
        assert!(err.to_string().contains("REFUSED"), "{err}");
        assert!(err.to_string().contains(BUILDER), "{err}");
        let err = hold_as(&wire, "fix/held", None, &builder)
            .await
            .expect_err("the builder's bare release");
        assert!(err.to_string().contains("REFUSED"), "{err}");
        assert_eq!(s.puts.lock().unwrap().len(), writes, "nothing written");
        assert!(
            boss_jobs::stranded::marked(
                &s.packets.lock().unwrap()[0]["steps"][1]["metadata"],
                "hold"
            )
            .is_some(),
            "a refused release leaves the hold on"
        );

        // An agent's shell with no run exported (a builder's later shell,
        // or the operator session — the record cannot tell which, review
        // c91ba45b) is not refused; the record says it was an agent's
        // shell and names no run.
        let agent = Releaser {
            run: None,
            agent_shell: true,
        };
        release(&wire, "fix/held", RUN, &agent, forge)
            .await
            .expect("a shell with no run is not refused");
        let md = s.packets.lock().unwrap()[0]["steps"][1]["metadata"].clone();
        assert!(md.get("hold").is_none(), "{md}");
        let rec = &md[boss_jobs::car::RELEASE];
        assert_eq!(rec["agent_shell"], json!(true), "{md}");
        assert!(rec.get("run").is_none(), "{md}");
        assert!(rec.get("child_session").is_none(), "{md}");
    }

    /// Another run releases, and is named; and the BARE form writes its
    /// own record too (review 5aa91689 N2) — under `hold_released`, not
    /// `release`, which the conductor reads as a review's release.
    #[tokio::test]
    async fn every_release_records_the_run_and_the_shell_that_gave_it() {
        use crate::review_verdict::{BARE_RELEASE, ReviewSourceRepo, record_in, release};
        const RUN: &str = "5eed5eed-0000-4000-8000-000000000000";
        let source = ReviewSourceRepo::new();
        let held = car(
            "ready",
            json!({ "hold": "area policy", boss_jobs::car::HOLD_SHA: source.head }),
        );
        let reviewer = source_review_run(RUN);
        let s = stub(vec![held, reviewer]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let forge = |r: &str| source.forge(r);
        record_in(
            source.path(),
            &wire,
            "fix/held",
            "release",
            "",
            Some(RUN),
            forge,
        )
        .await
        .expect("the reviewer records RELEASE at H1");
        let other = Releaser {
            run: Some(RUN.into()),
            agent_shell: true,
        };
        release(&wire, "fix/held", RUN, &other, forge)
            .await
            .expect("another run releases on the verdict");
        let md = s.packets.lock().unwrap()[0]["steps"][1]["metadata"].clone();
        assert_eq!(md[boss_jobs::car::RELEASE]["run"], json!(RUN), "{md}");
        assert_eq!(md[boss_jobs::car::RELEASE]["agent_shell"], json!(true));

        // A person's shell lifts an operator brake: recorded, unrefused.
        hold(&wire, "fix/held", Some("waiting on a kubectl delete"))
            .await
            .expect("holds");
        hold_as(&wire, "fix/held", None, &Releaser::default())
            .await
            .expect("a person's shell releases");
        let md = s.packets.lock().unwrap()[0]["steps"][1]["metadata"].clone();
        assert!(md.get("hold").is_none(), "{md}");
        let lifted = &md[BARE_RELEASE];
        assert_eq!(lifted["hold"], json!("waiting on a kubectl delete"), "{md}");
        assert_eq!(lifted["by"], json!("claude@algedonic.dev"), "{md}");
        assert_eq!(lifted["agent_shell"], json!(false), "{md}");
        assert!(lifted["at"].as_str().is_some_and(|a| !a.is_empty()), "{md}");
        assert_eq!(
            md[boss_jobs::car::RELEASE]["run"],
            json!(RUN),
            "the review's release is left as it was"
        );
    }

    /// A bare release of a REVIEW hold says the conductor will hold it
    /// again; of any other hold, that it boards.
    #[test]
    fn a_bare_release_of_a_review_hold_says_it_does_not_board() {
        let review = json!({"metadata": {boss_jobs::car::HOLD_SHA: "1111"}});
        assert!(bare_release_note(&review).contains("--review"));
        assert_eq!(
            bare_release_note(&json!({"metadata": {}})),
            "it boards at the next tick"
        );
    }

    /// A HOLD PLACED AFTER A RELEASE IS NOT A REVIEW HOLD (backlog
    /// 6c463c66). `boss hold` and the conductor's red-train hold write
    /// through `hold_patch` over the step as it stands. A released car
    /// still carries the `hold_sha` its release lifted, so the bare
    /// release used to say "this was a REVIEW hold" of a car its release
    /// boards. The patch now deletes that head, and the note reads true.
    #[test]
    fn a_hold_over_a_release_reads_as_no_review_hold_once_written() {
        let h1 = "1111111111111111111111111111111111111111";
        let released = json!({ boss_jobs::car::HOLD_SHA: h1, "agent_run": "run-r",
                               boss_jobs::car::RELEASE: {"sha": h1, "review": "run-r"} });
        let patch = hold_patch(&released, "held for the restart");
        let mut after = released.as_object().cloned().unwrap();
        for (k, v) in patch.as_object().unwrap() {
            if v.is_null() {
                after.remove(k);
            } else {
                after.insert(k.clone(), v.clone());
            }
        }
        let review = json!({ "metadata": after });
        assert_eq!(
            boss_jobs::stranded::marked(&review["metadata"], "hold").as_deref(),
            Some("held for the restart")
        );
        assert_eq!(bare_release_note(&review), "it boards at the next tick");
        assert_eq!(
            review["metadata"][boss_jobs::car::RELEASE]["sha"],
            json!(h1),
            "the release it boards on stays"
        );
    }

    #[tokio::test]
    async fn immutable_record_reads_distinguish_absence_from_refusal_and_damage() {
        use axum::{Router, body::Body, extract::Path, http::StatusCode, response::Response};
        use boss_core::{
            actor::ActorId,
            job::{JobId, StepId},
            publisher::EventStamp,
        };
        let job = uuid::Uuid::from_u128(1);
        let step = uuid::Uuid::from_u128(2);
        let original = boss_jobs::first_record::FirstRecord::new(
            JobId::from_uuid(job),
            StepId::from_uuid(step),
            "valid",
            &serde_json::from_str("9.0").unwrap(),
            &EventStamp::new(
                "jobs.record",
                ActorId::RegisteredAgent("agent-codex".into()),
            ),
            uuid::Uuid::from_u128(3),
        );
        let served = original.clone();
        let app = Router::new().route(
            "/api/jobs/{job}/steps/{step}/records/{key}",
            axum::routing::get(
                move |Path((_job, _step, key)): Path<(String, String, String)>| {
                    let original = served.clone();
                    async move {
                        let (status, body) = match key.as_str() {
                            "missing" => (StatusCode::NOT_FOUND, "not found".into()),
                            "forbidden" => (StatusCode::FORBIDDEN, "denied".into()),
                            "broken" => (StatusCode::INTERNAL_SERVER_ERROR, "broken".into()),
                            "malformed" => (StatusCode::OK, "not JSON".into()),
                            "empty" => (StatusCode::OK, String::new()),
                            "mismatch" => {
                                (StatusCode::OK, serde_json::to_string(&original).unwrap())
                            }
                            _ => (StatusCode::OK, serde_json::to_string(&original).unwrap()),
                        };
                        Response::builder()
                            .status(status)
                            .body(Body::from(body))
                            .unwrap()
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let wire = Wire::at(
            format!("http://{}", listener.local_addr().unwrap()),
            named(),
        )
        .unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        assert_eq!(
            wire.immutable_record(job, step, "missing").await.unwrap(),
            None
        );
        for key in ["forbidden", "broken", "malformed", "empty", "mismatch"] {
            assert!(
                wire.immutable_record(job, step, key).await.is_err(),
                "{key} cannot mean absent"
            );
        }
        assert_eq!(
            wire.immutable_record(job, step, "valid").await.unwrap(),
            Some(original)
        );
        server.abort();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let wire = Wire::at(
            format!("http://{}", listener.local_addr().unwrap()),
            named(),
        )
        .unwrap();
        let accepted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let server_accepted = accepted.clone();
        let request_heads = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let server_heads = request_heads.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                server_accepted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                // Damage the response only AFTER the client sent its request.
                // An accept-and-drop has not established that boundary, and a
                // three-second wall clock also measures fixture scheduling.
                let request = crate::sor_client::stub::read_request(&mut socket).await;
                server_heads.lock().unwrap().push(request);
                drop(socket);
            }
        });
        // Hang bound only: request provenance, error classification and the
        // actual attempt count below are the assertions, not query latency.
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(120),
            wire.immutable_record(job, step, "missing"),
        )
        .await
        .expect("the local transport-damage fixture must finish");
        let error = result.expect_err("network failure cannot mean absent");
        assert!(
            error
                .downcast_ref::<reqwest::Error>()
                .is_some_and(|error| !error.is_connect()),
            "the fixture must fail after connection, not at admission: {error:#}"
        );
        assert_eq!(
            accepted.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "a post-request disconnect must not resend the GET"
        );
        assert!(
            request_heads.lock().unwrap()[0].starts_with(&format!(
                "GET /api/jobs/{job}/steps/{step}/records/missing HTTP/1.1\r\n"
            )),
            "the fixture must consume the actual GET before closing the connection"
        );
        server.abort();
    }

    #[tokio::test]
    async fn a_bare_release_cannot_downgrade_the_pinned_protocol_through_projection() {
        let s = stub_with_protocol(vec![car("ready",json!({"hold":"FORMAL required","agent_executor_provenance":"advisory"}))],
            json!({"kind":"ship-a-change","version":7,"status":"active","steps":[{"title":"review","agent":{"profile":"reviewer","model":"gpt-6.1-sol","budget_usd":1,"effort":"low","executor_provenance":"verified"}}]})).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        assert!(
            hold(&wire, "fix/held", None).await.is_err(),
            "an editable advisory projection cannot erase the immutable requirement"
        );
        assert!(
            s.puts.lock().unwrap().is_empty(),
            "refuse before the first write"
        );
    }

    #[tokio::test]
    async fn a_hold_can_reserve_the_cars_release_for_a_person() {
        // THE OVERRIDE (design 393bdef6 Q1, backlog 0cfc57e6): `boss hold
        // --releaser emp-david` writes the hold AND the actor the release
        // is reserved for, in one merge, on the review step the release
        // door's judge reads; the release rule then leaves the car to him.
        let s = stub(vec![car("ready", json!({}))]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        hold_reserved(
            &wire,
            "fix/held",
            "David releases this one",
            Some(" emp-david "),
        )
        .await
        .expect("holds, reserved");
        assert_eq!(
            s.puts.lock().unwrap()[0].1,
            json!({ "hold": "David releases this one", "operator_stop":true,"hold_placed_at_head":null, boss_jobs::car::RELEASER: "emp-david" })
        );
        let car = s.packets.lock().unwrap()[0].clone();
        assert_eq!(
            boss_jobs::car_release::reserved_for(&car),
            Some("emp-david"),
            "the judge's reader reads it back"
        );
        // A blank releaser names no one, and is refused before any write.
        assert!(
            hold_reserved(&wire, "fix/held", "x", Some("  "))
                .await
                .is_err()
        );
        assert_eq!(s.puts.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn reholding_cannot_transfer_an_existing_persons_reservation() {
        let s = stub(vec![car(
            "ready",
            json!({"hold":"David only","releaser":"emp-david"}),
        )])
        .await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        assert!(
            hold_reserved(&wire, "fix/held", "David only", Some("agent-codex"))
                .await
                .is_err(),
            "a hold must judge the old reservation before replacing it"
        );
        assert!(
            s.puts.lock().unwrap().is_empty(),
            "no reservation write before refusal"
        );
    }

    #[tokio::test]
    async fn malformed_review_gate_envelope_does_not_skip_rehold_authority_before_writing() {
        for poison in [None, Some(json!({})), Some(json!(null))] {
            let mut md = json!({"hold":"David only","releaser":"emp-david"});
            if let Some(poison) = poison {
                md["gate_submission"] = poison;
            }
            let s = stub(vec![car("ready", md)]).await;
            let wire = Wire::at(s.base.clone(), named()).unwrap();
            assert!(
                hold_reserved(&wire, "fix/held", "David only", Some("agent-codex"))
                    .await
                    .is_err()
            );
            assert!(
                s.puts.lock().unwrap().is_empty(),
                "raw reservation authority must refuse before a write"
            );
        }
    }

    #[tokio::test]
    async fn malformed_review_gate_envelope_does_not_falsely_fail_a_held_readback() {
        for poison in [None, Some(json!({})), Some(json!(null))] {
            let mut md = json!({"hold":"David only","releaser":"emp-david"});
            if let Some(poison) = poison {
                md["gate_submission"] = poison;
            }
            let s = stub(vec![car("ready", md)]).await;
            let wire = Wire::at(s.base.clone(), named()).unwrap();
            hold(&wire, "fix/held", Some("David only"))
                .await
                .expect("the raw held marker reads back as held");
            assert_eq!(s.puts.lock().unwrap().len(), 2);
        }
    }

    #[tokio::test]
    async fn reholding_preserves_directional_unique_alias_and_exact_owner_authority() {
        let owner = json!({"id":"agent-owner","aliases":["owner@login.example"]});
        for (reserved, actor, rows, allowed) in [
            ("emp-david", "emp-david", None, true),
            (
                "emp-david",
                "agent-codex",
                Some(json!([{"id":"agent-codex","aliases":["emp-david"]}])),
                false,
            ),
            (
                "agent-owner",
                "owner@login.example",
                Some(json!([owner.clone()])),
                true,
            ),
            (
                "owner@login.example",
                "agent-owner",
                Some(json!([owner.clone()])),
                false,
            ),
            (
                "agent-owner",
                "owner@login.example",
                Some(json!([owner,{"id":"agent-other","aliases":["owner@login.example"]}])),
                false,
            ),
        ] {
            let mut protocol = json!({"kind":"ship-a-change","version":7,"status":"active","steps":[{"title":"review"}]});
            if let Some(rows) = rows {
                protocol["release_actor_rows"] = rows;
            }
            let s = stub_with_protocol(
                vec![car(
                    "ready",
                    json!({"hold":"owner only","releaser":reserved}),
                )],
                protocol,
            )
            .await;
            let wire = Wire::at(
                s.base.clone(),
                Some(identity::Caller {
                    id: actor.into(),
                    source: identity::Source::Env,
                }),
            )
            .unwrap();
            let answer = hold_reserved(&wire, "fix/held", "owner only", Some("agent-next")).await;
            assert_eq!(answer.is_ok(), allowed, "{reserved}/{actor}: {answer:?}");
            assert_eq!(s.puts.lock().unwrap().len(), 2 * usize::from(allowed));
        }
    }

    #[tokio::test]
    async fn operator_stop_keeps_an_inherited_review_binding() {
        for inherited in [false, true] {
            let mut md = json!({"agent_run":"5eed5eed-0000-4000-8000-000000000000"});
            if inherited {
                md["hold"] = json!("existing gate review hold at the earlier head");
                md["hold_sha"] = json!("2".repeat(40));
            }
            let s = stub(vec![car("ready", md)]).await;
            let wire = Wire::at(s.base.clone(), named()).unwrap();
            hold_inner(
                &wire,
                "fix/held",
                Some("operator STOP after RELEASE verdict"),
                None,
                &Releaser::default(),
                |_| Ok("1".repeat(40)),
            )
            .await
            .unwrap();
            let held = s.packets.lock().unwrap()[0].clone();
            assert_eq!(
                boss_jobs::car_release::hold_sha(&held),
                inherited.then_some("2".repeat(40)).as_deref(),
                "the STOP must not erase the review obligation: {held}"
            );
            assert_eq!(
                held.pointer("/steps/1/metadata/operator_stop"),
                Some(&json!(true))
            );
            assert_eq!(
                held.pointer("/steps/1/metadata/hold_placed_at_head")
                    .and_then(Value::as_str),
                Some("1".repeat(40).as_str()),
                "observational forge evidence only"
            );
        }
    }

    #[tokio::test]
    async fn operator_stop_survives_an_unread_forge() {
        let s = stub(vec![car("ready", json!({"hold_sha":"1".repeat(40)}))]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        hold_inner(
            &wire,
            "fix/held",
            Some("STOP while forge is dark"),
            None,
            &Releaser::default(),
            |_| bail!("forge dark"),
        )
        .await
        .expect("STOP must be written");
        let held = s.packets.lock().unwrap()[0].clone();
        assert_eq!(
            boss_jobs::car_release::hold_sha(&held),
            Some("1".repeat(40).as_str())
        );
        assert!(held.to_string().contains("STOP while forge is dark"));
        assert_eq!(s.puts.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn operator_stop_is_persisted_before_any_optional_forge_observation() {
        let s = stub(vec![car("ready", json!({"hold_sha":"1".repeat(40)}))]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        hold_inner(
            &wire,
            "fix/held",
            Some("STOP before network observation"),
            None,
            &Releaser::default(),
            |_| {
                let held = s.packets.lock().unwrap()[0].clone();
                assert_eq!(
                    held.pointer("/steps/1/metadata/hold")
                        .and_then(Value::as_str),
                    Some("STOP before network observation"),
                    "the forge may block indefinitely"
                );
                assert_eq!(
                    boss_jobs::car_release::hold_sha(&held),
                    Some("1".repeat(40).as_str())
                );
                bail!("forge unavailable after STOP")
            },
        )
        .await
        .unwrap();
        assert_eq!(s.puts.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn operational_stop_then_bare_release_boards_a_clear_diff() {
        let s = stub(vec![car(
            "ready",
            json!({"authority_role":"platform-admin"}),
        )])
        .await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        hold_inner(
            &wire,
            "fix/held",
            Some("waiting on a kubectl delete"),
            None,
            &Releaser::default(),
            |_| Ok("1".repeat(40)),
        )
        .await
        .unwrap();
        hold(&wire, "c6bd173e", None).await.unwrap();
        let car = s.packets.lock().unwrap()[0].clone();
        assert_eq!(
            crate::mutating_verb::dock(
                &car,
                &"1".repeat(40),
                || crate::mutating_verb::Judgement::Clear,
                |_, _| Err("no replay".into())
            ),
            crate::mutating_verb::Dock::Board
        );
    }

    #[tokio::test]
    async fn operator_stop_over_review_hold_then_bare_release_still_needs_review() {
        let head = "1".repeat(40);
        for reason in ["gate review", "different operator reason"] {
            let s = stub(vec![car(
                "ready",
                json!({"hold":"gate review","hold_sha":head}),
            )])
            .await;
            let wire = Wire::at(s.base.clone(), named()).unwrap();
            hold_inner(
                &wire,
                "fix/held",
                Some(reason),
                None,
                &Releaser::default(),
                |_| Ok(head.clone()),
            )
            .await
            .unwrap();
            hold(&wire, "c6bd173e", None).await.unwrap();
            let after = s.packets.lock().unwrap()[0].clone();
            assert!(after.pointer("/steps/1/metadata/operator_stop").is_none());
            assert_eq!(
                boss_jobs::car_release::hold_sha(&after),
                Some(head.as_str())
            );
            assert!(matches!(
                crate::mutating_verb::dock(
                    &after,
                    &head,
                    || crate::mutating_verb::Judgement::Clear,
                    |_, _| Err("no replay".into())
                ),
                crate::mutating_verb::Dock::Hold { .. }
            ));
        }
    }

    #[tokio::test]
    async fn operator_stop_reservation_preserves_the_yards_inherited_head() {
        let head = "1".repeat(40);
        let s = stub(vec![car(
            "ready",
            json!({"hold":"gate review","hold_sha":head}),
        )])
        .await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        hold_inner(
            &wire,
            "fix/held",
            Some("reserved STOP"),
            Some("emp-david"),
            &Releaser::default(),
            |_| Ok(head.clone()),
        )
        .await
        .unwrap();
        let held = s.packets.lock().unwrap()[0].clone();
        assert_eq!(boss_jobs::car_release::hold_sha(&held), Some(head.as_str()));
        assert_eq!(
            boss_jobs::car_release::reserved_for(&held),
            Some("emp-david")
        );
        assert_eq!(
            held.pointer("/steps/1/metadata/operator_stop"),
            Some(&json!(true))
        );
    }

    #[tokio::test]
    async fn unread_or_moving_forge_never_prevents_an_operator_stop() {
        for scenario in ["dark", "malformed", "moved", "recheck-unread"] {
            let s = stub(vec![car("ready", json!({}))]).await;
            let wire = Wire::at(s.base.clone(), named()).unwrap();
            let mut calls = 0;
            let answer = hold_inner(
                &wire,
                "fix/held",
                Some("review"),
                None,
                &Releaser::default(),
                |reference| {
                    assert_eq!(reference, "refs/heads/fix/held");
                    calls += 1;
                    match (scenario, calls) {
                        ("dark", _) | ("recheck-unread", 2) => bail!("forge unavailable"),
                        ("malformed", _) => Ok("z".repeat(40)),
                        ("moved", 2) => Ok("2".repeat(40)),
                        _ => Ok("1".repeat(40)),
                    }
                },
            )
            .await;
            assert!(answer.is_ok(), "{scenario}: {answer:?}");
            assert_eq!(
                s.puts.lock().unwrap().len(),
                1,
                "{scenario}: STOP is written"
            );
            let held = s.packets.lock().unwrap()[0].clone();
            assert!(boss_jobs::car_release::hold_sha(&held).is_none());
            assert!(
                held.pointer("/steps/1/metadata/hold_placed_at_head")
                    .is_none()
            );
        }
    }

    #[tokio::test]
    async fn operator_head_is_an_observation_not_a_post_write_forge_reservation() {
        let s = stub(vec![car("ready", json!({}))]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let mut calls = 0;
        hold_inner(
            &wire,
            "fix/held",
            Some("review"),
            None,
            &Releaser::default(),
            |_| {
                calls += 1;
                Ok(if calls == 3 { "2" } else { "1" }.repeat(40))
            },
        )
        .await
        .expect("later forge movement cannot invalidate the STOP");
        assert_eq!(calls, 2);
        assert_eq!(s.puts.lock().unwrap().len(), 2);
        assert_eq!(
            s.packets.lock().unwrap()[0]
                .pointer("/steps/1/metadata/hold_placed_at_head")
                .and_then(Value::as_str),
            Some("1".repeat(40).as_str())
        );
    }

    #[tokio::test]
    async fn operational_rehold_records_evidence_without_reusing_an_old_release() {
        use boss_jobs::car_release::{JudgedHold, ReleaseAsk, judge};
        let head = "1".repeat(40);
        let reviewer = "5eed5eed-0000-4000-8000-000000000000";
        let s = stub(vec![car(
            "ready",
            json!({"hold_sha":head,"agent_run":reviewer,
            "release":{"sha":head,"review":reviewer}}),
        )])
        .await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        hold_inner(
            &wire,
            "fix/held",
            Some("new operational stop"),
            None,
            &Releaser::default(),
            |_| Ok(head.clone()),
        )
        .await
        .expect("preserve the post-release hold contract");
        let held = s.packets.lock().unwrap()[0].clone();
        assert!(boss_jobs::car_release::hold_sha(&held).is_none());
        let run = json!({"id":reviewer,"kind":"agent-run","metadata":{
            "review":crate::review_verdict::review_record(&held,&head,"release","old approval","t")}});
        let ask = ReleaseAsk {
            review: reviewer.into(),
            hold: JudgedHold::of(&held),
            ..Default::default()
        };
        let why = judge(
            &wire,
            &held,
            &run,
            &ask,
            "automation:rule:release-a-held-car-on-its-reviewer-verdict",
            "t",
        )
        .await
        .expect_err("the earlier review cannot release this operational hold");
        assert!(why.contains("operator_stop"), "{why}");
        assert_eq!(
            s.puts.lock().unwrap().len(),
            2,
            "the old release never clears the new hold"
        );
    }

    #[tokio::test]
    async fn a_new_hold_opens_the_changes_repair_at_its_forge_head() {
        let head = "1".repeat(40);
        let reviewer = "5eed5eed-0000-4000-8000-000000000000";
        let s = stub(vec![car("ready", json!({"agent_run":reviewer}))]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        hold(&wire, "fix/held", Some("combined-tree changes"))
            .await
            .expect("a formerly unheld car can be held");
        let held = s.packets.lock().unwrap()[0].clone();
        let run = json!({"id":reviewer,"kind":"agent-run","metadata":{
            "packet":held["id"],"step":"review",
            "review":crate::review_verdict::review_record(&held,&head,"changes","repair the combined tree","t")
        }});
        let repair = crate::dispatch::repair_owed_at_head(&held, &run, &head)
            .expect("the current forge head admits the CHANGES repair without binding the STOP");
        assert_eq!(repair.head, head);
        let mut stale = run.clone();
        stale["metadata"]["review"]["reviewed_sha"] = json!("2".repeat(40));
        assert!(crate::dispatch::repair_owed_at_head(&held, &stale, &head).is_err());
    }

    #[tokio::test]
    async fn an_operator_stop_is_not_lifted_even_by_a_later_release_review() {
        use crate::review_verdict::{ReviewSourceRepo, record_in};
        use boss_jobs::car_release::{JudgedHold, ReleaseAsk, judge};
        let source = ReviewSourceRepo::new();
        let reviewer = "5eed5eed-0000-4000-8000-000000000000";
        let s = stub(vec![
            car("ready", json!({"agent_run":reviewer})),
            source_review_run(reviewer),
        ])
        .await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        hold_inner(
            &wire,
            "fix/held",
            Some("independent review"),
            None,
            &Releaser::default(),
            |r| source.forge(r),
        )
        .await
        .expect("hold a car originally parked without one");
        record_in(
            source.path(),
            &wire,
            "fix/held",
            "release",
            "no findings",
            Some(reviewer),
            |r| source.forge(r),
        )
        .await
        .expect("the independent reviewer retains its actual source record");
        let held = s.packets.lock().unwrap()[0].clone();
        let run = s.packets.lock().unwrap()[1].clone();
        let ask = ReleaseAsk {
            review: reviewer.into(),
            hold: JudgedHold::of(&held),
            ..Default::default()
        };
        let why = judge(
            &wire,
            &held,
            &run,
            &ask,
            "automation:rule:release-a-held-car-on-its-reviewer-verdict",
            "t",
        )
        .await
        .expect_err("an automatic reviewer verdict cannot lift an operator STOP");
        assert!(why.contains("operator_stop"), "{why}");
        assert!(boss_jobs::stranded::marked(&held["steps"][1]["metadata"], "hold").is_some());
    }

    #[tokio::test]
    async fn hold_then_release_write_the_marker_on_the_review_step() {
        let s = stub(vec![car(
            "ready",
            json!({ "authority_role": "platform-admin" }),
        )])
        .await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        hold(&wire, "fix/held", Some("waiting on a kubectl delete"))
            .await
            .expect("holds");
        {
            let puts = s.puts.lock().unwrap();
            assert_eq!(puts.len(), 2);
            assert_eq!(
                puts[0].0, "/c6bd173e-3dc9-426f-8fff-866a3b2a6117/steps/s-review/metadata",
                "the STOP marker and reason are one merge-door write"
            );
            assert_eq!(
                puts[0].1,
                json!({ "hold": "waiting on a kubectl delete", "operator_stop":true, "hold_placed_at_head":null })
            );
            assert_eq!(
                puts[1].1,
                json!({"hold_placed_at_head":"1".repeat(40)}),
                "separate observational write after STOP"
            );
        }
        assert_eq!(
            boss_jobs::stranded::marked(
                &s.packets.lock().unwrap()[0]["steps"][1]["metadata"],
                "hold"
            )
            .as_deref(),
            Some("waiting on a kubectl delete")
        );
        hold(&wire, "c6bd173e", None).await.expect("releases");
        {
            // THE DEFECT (e39a9d2a): release cleared `hold` by OMISSION
            // through the step PUT, which now refuses a metadata body
            // that drops a stored key (the stub models the refusal). It
            // is a null through the merge door instead.
            let puts = s.puts.lock().unwrap();
            assert_eq!(
                puts[2].0,
                "/c6bd173e-3dc9-426f-8fff-866a3b2a6117/steps/s-review/metadata"
            );
            assert_eq!(puts[2].1["hold"], json!(null), "{:?}", puts[2].1);
            assert_eq!(
                puts[2].1[crate::review_verdict::BARE_RELEASE]["hold"],
                json!("waiting on a kubectl delete"),
                "the bare release records what it lifted"
            );
        }
        let md = s.packets.lock().unwrap()[0]["steps"][1]["metadata"].clone();
        assert!(md.get("hold").is_none(), "{md}");
        assert_eq!(md["authority_role"], json!("platform-admin"));
        // Releasing again is a no-op that says so, not a write.
        hold(&wire, "fix/held", None)
            .await
            .expect("nothing to release");
        assert_eq!(s.puts.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn a_hold_refuses_a_car_collected_by_an_open_train_without_writing() {
        let held = car("ready", json!({}));
        let train_id = "01234567-1234-4234-8234-012345678901";
        let train = json!({"id":train_id,"kind":"pr-train","status":"open",
            "metadata":{"boarded_jobs":[held["id"].clone()]}});
        let s = stub(vec![held, train]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let error = hold(&wire, "fix/held", Some("review before boarding"))
            .await
            .expect_err("a hold cannot brake an already collected car");
        assert!(format!("{error:#}").contains(train_id), "{error:#}");
        assert!(s.puts.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn closed_or_cancelled_train_history_does_not_refuse_a_docked_hold() {
        for status in ["closed", "cancelled"] {
            let held = car("ready", json!({}));
            let train = json!({"id":"01234567-1234-4234-8234-012345678901",
                "kind":"pr-train","status":status,"metadata":{"boarded_jobs":[held["id"].clone()]}});
            let s = stub(vec![held, train]).await;
            hold(
                &Wire::at(s.base.clone(), named()).unwrap(),
                "fix/held",
                Some("review"),
            )
            .await
            .expect("historical train does not collect a current car");
            assert_eq!(s.puts.lock().unwrap().len(), 2);
        }
    }

    #[tokio::test]
    async fn an_unread_collecting_train_cannot_authorise_a_hold() {
        for (status, boarded) in [
            (Value::Null, json!([])),
            (json!("open"), Value::Null),
            (json!("open"), json!([42])),
        ] {
            let train = json!({"id":"01234567-1234-4234-8234-012345678901",
                "kind":"pr-train","status":status,"metadata":{"boarded_jobs":boarded}});
            let s = stub(vec![car("ready", json!({})), train]).await;
            hold(
                &Wire::at(s.base.clone(), named()).unwrap(),
                "fix/held",
                Some("review"),
            )
            .await
            .expect_err("unread train is not a clear consist");
            assert!(s.puts.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn hold_refuses_a_blank_reason_a_landed_car_and_an_unknown_one_before_any_write() {
        let s = stub(vec![
            car("ready", json!({})),
            json!({ "id": "aaaaaaaa-0000-0000-0000-000000000000", "kind": "ship-a-change",
                    "status": "open", "title": "landed", "metadata": { "branch": "fix/landed" },
                    "steps": [json!({ "id": "s-r", "spec_slug": "review", "status": "completed", "metadata": {} })] }),
        ])
        .await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let err = hold(&wire, "fix/held", Some("  "))
            .await
            .expect_err("blank");
        assert!(err.to_string().contains("--reason is blank"), "{err}");
        let err = hold(&wire, "fix/landed", Some("x"))
            .await
            .expect_err("landed");
        assert!(err.to_string().contains("review is completed"), "{err}");
        let err = hold(&wire, "fix/nothing", Some("x"))
            .await
            .expect_err("unknown");
        assert!(
            err.to_string()
                .contains("no ship-a-change car for \"fix/nothing\""),
            "{err}"
        );
        assert!(s.puts.lock().unwrap().is_empty());
    }

    // ------------------------------------------------------------------
    // `boss release --diagnosis-file` — the look that clears a struck
    // car (backlog c96aac11)
    // ------------------------------------------------------------------

    const STRUCK_CAR: &str = "c6bd173e-3dc9-426f-8fff-866a3b2a6117";
    const RED_TRAIN: &str = "7a1b2c3d-0000-4000-8000-000000000001";
    const RED_RUN: &str = "9f8e7d6c-0000-4000-8000-000000000002";
    const GREEN_RUN: &str = "9f8e7d6c-0000-4000-8000-000000000003";
    const OTHER_TRAIN: &str = "7a1b2c3d-0000-4000-8000-000000000004";
    const OTHER_RUN: &str = "9f8e7d6c-0000-4000-8000-000000000005";
    const HELD: &str = "held after 2 red trains — needs a look before it boards again";

    /// The strike release, given from a shell that is no run.
    async fn struck_release(wire: &Wire, given: &str, diagnosis: &str) -> Result<()> {
        crate::strike_release::release_struck(wire, given, diagnosis, &Releaser::default()).await
    }

    /// A car the conductor holds after two red trains: no review marker,
    /// `red_trains` at the compiled max, the hold's own skip note.
    fn struck_car() -> Value {
        let mut c = car("ready", json!({ "authority_role": "platform-admin" }));
        c["metadata"]["red_trains"] = json!(2);
        c["metadata"]["skip_reason"] = json!(HELD);
        c
    }

    fn train_gate_run(id: &str, train: &str, verdict: &str) -> Value {
        json!({
            "id": id, "kind": "gate-run", "status": "closed", "title": "gate train/x",
            "metadata": { "train_gate": true, "train": train, "branch": "train/x" },
            "steps": [{ "id": format!("s-v-{id}"), "spec_slug": "record-verdict",
                        "status": "completed", "metadata": { "verdict": verdict } }],
        })
    }

    fn a_train(id: &str, boarded: &[&str]) -> Value {
        json!({ "id": id, "kind": "pr-train", "status": "closed", "title": "train",
                "metadata": { "boarded_jobs": boarded }, "steps": [] })
    }

    /// The yard as it stood on 2026-09-25: the car rode a red train; a
    /// green run and a red train it never rode sit beside it.
    fn the_yard() -> Vec<Value> {
        vec![
            struck_car(),
            a_train(
                RED_TRAIN,
                &[STRUCK_CAR, "dcdc6c64-0000-4000-8000-000000000009"],
            ),
            train_gate_run(RED_RUN, RED_TRAIN, "failed"),
            train_gate_run(GREEN_RUN, RED_TRAIN, "green"),
            a_train(OTHER_TRAIN, &["dcdc6c64-0000-4000-8000-000000000009"]),
            train_gate_run(OTHER_RUN, OTHER_TRAIN, "failed"),
        ]
    }

    /// Native cancelled train8de: completed Forge web failure, checked
    /// GREEN assembled gate433, immutable boarding of carbe8. Copied
    /// records are the measured shape, not a guessed gate-only fixture.
    #[tokio::test]
    async fn diagnosed_native_forge_failure_with_green_gate_releases_only_the_boarded_car() {
        let car: Value =
            serde_json::from_str(include_str!("../tests/fixtures/strike-recovery/car.json"))
                .unwrap();
        let train: Value =
            serde_json::from_str(include_str!("../tests/fixtures/strike-recovery/train.json"))
                .unwrap();
        let gate: Value =
            serde_json::from_str(include_str!("../tests/fixtures/strike-recovery/gate.json"))
                .unwrap();
        let car_id = car["id"].as_str().unwrap().to_owned();
        let gate_id = gate["id"].as_str().unwrap().to_owned();
        assert_eq!(crate::strike_release::red_trains(&car), 2);
        assert_eq!(
            crate::train_gate::standing(&gate),
            crate::train_gate::Standing::Green
        );
        let original = json!({"by": "earlier-look"});
        let mut car = car;
        car["metadata"]["strike_releases"] = json!([original.clone()]);
        let s = stub(vec![car, train, gate]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let diagnosis = format!(
            "Forge CI web failed ownership checks; gate {gate_id} was GREEN. Repaired source is independently reviewed; this is the exact train the car rode."
        );
        struck_release(&wire, &car_id, &diagnosis)
            .await
            .expect("approved combined failing train evidence");
        let puts = s.puts.lock().unwrap();
        assert_eq!(puts.len(), 1);
        assert_eq!(puts[0].0, format!("/{car_id}/metadata"));
        let after = s.packets.lock().unwrap()[0].clone();
        assert!(after["metadata"].get("red_trains").is_none());
        let looks = after["metadata"]["strike_releases"].as_array().unwrap();
        assert_eq!(looks.len(), 2);
        assert_eq!(looks[0], original);
        assert_eq!(looks[1]["gate_runs"], json!([gate_id]));
        assert_eq!(looks[1]["diagnosis"], diagnosis);
        assert_eq!(looks[1]["by"], "claude@algedonic.dev");
    }

    #[tokio::test]
    async fn combined_strike_evidence_refuses_unknown_unrelated_and_nonfailed_records_without_writes()
     {
        let car: Value =
            serde_json::from_str(include_str!("../tests/fixtures/strike-recovery/car.json"))
                .unwrap();
        let train: Value =
            serde_json::from_str(include_str!("../tests/fixtures/strike-recovery/train.json"))
                .unwrap();
        let gate: Value =
            serde_json::from_str(include_str!("../tests/fixtures/strike-recovery/gate.json"))
                .unwrap();
        let car_id = car["id"].as_str().unwrap().to_owned();
        let gate_id = gate["id"].as_str().unwrap().to_owned();
        let ci_index = train["steps"]
            .as_array()
            .unwrap()
            .iter()
            .position(|s| s["spec_slug"] == "ci")
            .unwrap();
        let verdict_index = gate["steps"]
            .as_array()
            .unwrap()
            .iter()
            .position(|s| s["spec_slug"] == "record-verdict")
            .unwrap();
        let cases = [
            ("train", "/kind".to_owned(), json!("ship-a-change")),
            ("train", "/metadata/boarded_jobs".to_owned(), json!([])),
            (
                "train",
                "/metadata/train_gate_run".to_owned(),
                json!(OTHER_RUN),
            ),
            ("train", format!("/steps/{ci_index}/status"), json!("ready")),
            (
                "train",
                format!("/steps/{ci_index}/metadata/train_gate_run"),
                json!(OTHER_RUN),
            ),
            (
                "train",
                format!("/steps/{ci_index}/metadata/forge_result"),
                json!("green"),
            ),
            (
                "train",
                format!("/steps/{ci_index}/metadata/forge_result"),
                json!("pending"),
            ),
            (
                "train",
                format!("/steps/{ci_index}/metadata/forge_result"),
                json!("aborted"),
            ),
            (
                "train",
                format!("/steps/{ci_index}/metadata/forge_result"),
                Value::Null,
            ),
            (
                "train",
                format!("/steps/{ci_index}/metadata/result"),
                json!("pending"),
            ),
            (
                "train",
                format!("/steps/{ci_index}/metadata/result"),
                json!("green"),
            ),
            ("gate", "/metadata/train".to_owned(), json!(OTHER_TRAIN)),
            ("gate", "/status".to_owned(), json!("open")),
            (
                "gate",
                format!("/steps/{verdict_index}/status"),
                json!("ready"),
            ),
            (
                "gate",
                format!("/steps/{verdict_index}/metadata/verdict"),
                json!("lost"),
            ),
            (
                "gate",
                format!("/steps/{verdict_index}/metadata/verdict"),
                json!("pending"),
            ),
            (
                "gate",
                format!("/steps/{verdict_index}/metadata/receipt"),
                Value::Null,
            ),
            (
                "gate",
                format!("/steps/{verdict_index}/metadata/receipt"),
                json!("unreadable receipt"),
            ),
            (
                "gate",
                format!("/steps/{verdict_index}/metadata/receipt"),
                json!({"verdict":"green", "head":"unrelated", "checks":[{"name":"fmt", "result":"pass"}]}),
            ),
            (
                "gate",
                format!("/steps/{verdict_index}/metadata/receipt"),
                json!({"verdict":"green", "head":gate["metadata"]["sha"], "checks":[]}),
            ),
            (
                "gate",
                format!("/steps/{verdict_index}/metadata/receipt"),
                json!({"verdict":"green", "head":gate["metadata"]["sha"], "checks":[{"name":"fmt", "result":"fail"}]}),
            ),
        ];
        for (which, path, value) in cases {
            let mut t = train.clone();
            let mut g = gate.clone();
            let record = if which == "train" { &mut t } else { &mut g };
            *record.pointer_mut(&path).unwrap() = value;
            let s = stub(vec![car.clone(), t, g]).await;
            let wire = Wire::at(s.base.clone(), named()).unwrap();
            struck_release(&wire, &car_id, &gate_id)
                .await
                .expect_err(&format!("refuse {which} {path}"));
            assert!(s.puts.lock().unwrap().is_empty(), "{which} {path} wrote");
            assert_eq!(s.packets.lock().unwrap()[0]["metadata"]["red_trains"], 2);
        }
    }

    /// THE REUSED CAR GATE (backlog cb2268d3). A one-car train that binds
    /// `train_gate_run` to its car's own green (`train_gate_reuse`,
    /// decision `reused`) files no train gate, so the gate-run its verdict
    /// rests on carries no `train` mark, and the verb refused it as "gates
    /// no train" — no strike-release path for that train at all. The same
    /// native records, reshaped that way: named alone it is still a car's
    /// gate and refused; named beside the train that binds it, it is that
    /// train's gate, judged by the same checked GREEN-plus-failing-CI rule
    /// (921c62af). A train that does not bind it does not make it one.
    #[tokio::test]
    async fn a_one_car_trains_reused_car_gate_counts_when_the_diagnosis_names_the_train() {
        let car: Value =
            serde_json::from_str(include_str!("../tests/fixtures/strike-recovery/car.json"))
                .unwrap();
        let mut train: Value =
            serde_json::from_str(include_str!("../tests/fixtures/strike-recovery/train.json"))
                .unwrap();
        let mut gate: Value =
            serde_json::from_str(include_str!("../tests/fixtures/strike-recovery/gate.json"))
                .unwrap();
        let car_id = car["id"].as_str().unwrap().to_owned();
        let gate_id = gate["id"].as_str().unwrap().to_owned();
        let train_id = train["id"].as_str().unwrap().to_owned();
        // The car's own gate-run: no train marks.
        let marks = gate["metadata"].as_object_mut().unwrap();
        marks.remove("train");
        marks.remove("train_gate");
        // The bind's stamp, as `train_gate_reuse::assess` writes it.
        train["metadata"]["train_gate_reuse"] = json!({
            "decision": "reused", "mode": "exact",
            "source": { "gate_run": gate_id, "mode": "full" },
        });
        let ci_index = train["steps"]
            .as_array()
            .unwrap()
            .iter()
            .position(|s| s["spec_slug"] == "ci")
            .unwrap();
        let both = format!(
            "Forge CI web failed on the other car's test; train {train_id} carried this car's \
             own green gate-run {gate_id} by reuse."
        );

        // Named alone, it is a car's gate: refused, nothing written.
        let s = stub(vec![car.clone(), train.clone(), gate.clone()]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let err = struck_release(&wire, &car_id, &gate_id)
            .await
            .expect_err("a car's gate named alone");
        assert!(format!("{err:#}").contains("gates no train"), "{err:#}");
        assert!(s.puts.lock().unwrap().is_empty());

        // A train that does not bind it — a shadow stamp, a stamp from
        // another run, a verdict resting on another run, no stamp — and
        // the reused train whose CI was green: each refused, nothing written.
        let cases = [
            (
                "/metadata/train_gate_reuse/decision".to_owned(),
                json!("would reuse"),
            ),
            (
                "/metadata/train_gate_reuse/source/gate_run".to_owned(),
                json!(OTHER_RUN),
            ),
            ("/metadata/train_gate_run".to_owned(), json!(OTHER_RUN)),
            ("/metadata/train_gate_reuse".to_owned(), Value::Null),
            (
                format!("/steps/{ci_index}/metadata/forge_result"),
                json!("green"),
            ),
        ];
        for (path, value) in cases {
            let mut t = train.clone();
            *t.pointer_mut(&path).unwrap() = value;
            let s = stub(vec![car.clone(), t, gate.clone()]).await;
            let wire = Wire::at(s.base.clone(), named()).unwrap();
            struck_release(&wire, &car_id, &both)
                .await
                .expect_err(&format!("refuse {path}"));
            assert!(s.puts.lock().unwrap().is_empty(), "{path} wrote");
        }

        // Bound, and named beside its train: the strike clears on the
        // gate-run, which is the id the look records.
        let s = stub(vec![car, train, gate]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        struck_release(&wire, &car_id, &both)
            .await
            .expect("the reused gate of the train the car rode");
        assert_eq!(s.puts.lock().unwrap().len(), 1);
        let after = s.packets.lock().unwrap()[0].clone();
        assert!(after["metadata"].get("red_trains").is_none(), "{after}");
        let looks = after["metadata"]["strike_releases"].as_array().unwrap();
        assert_eq!(looks.last().unwrap()["gate_runs"], json!([gate_id]));
    }

    /// The verb end to end: the diagnosis names the red gate-run the car
    /// rode, one write to the JOB's merge door clears the strikes and
    /// the hold's note and appends the look, and the car reads back
    /// boardable. A second look appends; the first stays.
    #[tokio::test]
    async fn a_struck_car_is_released_on_a_diagnosis_naming_a_red_gate_run_it_rode() {
        let s = stub(the_yard()).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let diagnosis = format!(
            "Both reds were car dcdc6c64's combined-tree stub gap, not this car: gate-run \
             {RED_RUN} failed only on its test. Also read {OTHER_RUN}, a train this car was not on."
        );
        struck_release(&wire, "fix/held", &diagnosis)
            .await
            .expect("released");
        {
            let puts = s.puts.lock().unwrap();
            assert_eq!(puts.len(), 1, "one write: {puts:?}");
            assert_eq!(
                puts[0].0,
                format!("/{STRUCK_CAR}/metadata"),
                "the job's merge door"
            );
            assert_eq!(puts[0].1["red_trains"], Value::Null);
            assert_eq!(puts[0].1["skip_reason"], Value::Null);
        }
        let car = s.packets.lock().unwrap()[0].clone();
        assert!(car["metadata"].get("red_trains").is_none(), "{car}");
        assert!(car["metadata"].get("skip_reason").is_none(), "{car}");
        assert_eq!(crate::train::car_hold_reason(&car, 2), None);
        assert_eq!(
            car["metadata"]["branch"],
            json!("fix/held"),
            "other keys stay"
        );
        let looks = car["metadata"]["strike_releases"].as_array().unwrap();
        assert_eq!(looks.len(), 1);
        assert_eq!(looks[0]["by"], json!("claude@algedonic.dev"));
        assert_eq!(looks[0]["red_trains_cleared"], json!(2));
        assert_eq!(
            looks[0]["gate_runs"],
            json!([RED_RUN]),
            "only the verified run is recorded as the evidence"
        );
        assert_eq!(looks[0]["diagnosis"], json!(diagnosis));
        assert!(
            chrono::DateTime::parse_from_rfc3339(looks[0]["at"].as_str().unwrap()).is_ok(),
            "{}",
            looks[0]["at"]
        );

        // Struck again later, looked at again: the list grows.
        s.packets.lock().unwrap()[0]["metadata"]["red_trains"] = json!(2);
        struck_release(&wire, "c6bd173e", &diagnosis)
            .await
            .expect("released again");
        let car = s.packets.lock().unwrap()[0].clone();
        let looks = car["metadata"]["strike_releases"].as_array().unwrap();
        assert_eq!(looks.len(), 2, "append-only: {looks:?}");
    }

    /// Every refusal names what the diagnosis failed to name, and none
    /// of them writes.
    #[tokio::test]
    async fn a_diagnosis_naming_no_red_gate_run_the_car_rode_is_refused_before_any_write() {
        let s = stub(the_yard()).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let err = struck_release(
            &wire,
            "fix/held",
            "looked at it, it is fine (dcdc6c64 was the cause)",
        )
        .await
        .expect_err("no id");
        assert!(err.to_string().contains("names no gate-run"), "{err}");

        let missing = "00000000-0000-4000-8000-00000000dead";
        let text = format!(
            "green {GREEN_RUN}; not its train {OTHER_RUN}; the car itself {STRUCK_CAR}; \
             nothing at {missing}"
        );
        let err = struck_release(&wire, "fix/held", &text)
            .await
            .expect_err("nothing qualifies");
        let err = err.to_string();
        assert!(err.contains("names no red train gate-run"), "{err}");
        assert!(err.contains(&format!("{GREEN_RUN} is not red")), "{err}");
        assert!(
            err.contains(&format!("{OTHER_RUN} gates train 7a1b2c3d")),
            "{err}"
        );
        assert!(err.contains("did not carry this car"), "{err}");
        assert!(
            err.contains(&format!("{STRUCK_CAR} is a ship-a-change")),
            "{err}"
        );
        assert!(
            err.contains(&format!("{missing} could not be read")),
            "{err}"
        );
        assert!(s.puts.lock().unwrap().is_empty());
        assert_eq!(
            s.packets.lock().unwrap()[0]["metadata"]["red_trains"],
            json!(2)
        );
    }

    #[tokio::test]
    async fn a_car_with_no_strikes_has_nothing_for_a_diagnosis_to_clear() {
        let s = stub(vec![car("ready", json!({}))]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let err = struck_release(&wire, "fix/held", RED_RUN)
            .await
            .expect_err("no strikes");
        assert!(
            err.to_string().contains("carries no red-train strikes"),
            "{err}"
        );
        assert!(s.puts.lock().unwrap().is_empty());
    }

    /// THE DEFECT (c96aac11): a bare `boss release` on the struck car
    /// answered "carries no hold" and exited 0. It now names the strikes
    /// and the door that records the look, and writes nothing.
    #[tokio::test]
    async fn a_bare_release_on_a_struck_car_names_the_diagnosis_door() {
        let s = stub(vec![struck_car()]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let err = hold(&wire, "fix/held", None)
            .await
            .expect_err("a struck car is not released by a bare release");
        let err = err.to_string();
        assert!(err.contains("2 red-train strike(s)"), "{err}");
        assert!(
            err.contains("boss release fix/held --diagnosis-file <PATH>"),
            "{err}"
        );
        assert!(s.puts.lock().unwrap().is_empty());
    }

    // -- the red-train hold a strike release clears (backlog 79129752) --
    //
    // Car 775feba5, 2026-11-05, read back from the system of record: train
    // 9b5c1889's gate 3082de78 went red at 06:17Z with the car the only
    // one aboard, on two tests it does not touch. The conductor struck it
    // (`red_trains` 1) and held its review step with the judged-red hold
    // below, verbatim, bound to no head. At 07:47Z `boss release
    // --diagnosis-file` named that gate-run, cleared the strike and
    // appended the look, and the review step kept the hold, so the car
    // never reached the dock.

    const T9B5C1889: &str = "9b5c1889-f729-4fda-8546-8802806ec539";
    const G3082DE78: &str = "3082de78-7834-4467-8d54-aaeb5cd52011";
    const HOLD_775FEBA5: &str = "held by the conductor: train 9b5c1889 was judged red (test) as the \
        only car aboard — first failing line: test: every_converge_tick_observes_the_site::the_page_\
        phase_stops_at_the_observation_deadline_and_says_so - panicked at crates/core/boss-testing/\
        tests/groups/../every_converge_tick_observes_the_site.rs:741:5: the record names the \
        deadline a… — rebuild it on current main, re-gate, then `boss release` it (a2d4d842, \
        b4a95f47)";

    /// Car 775feba5's review step as it stood after the conductor's hold,
    /// with `extra` merged over it.
    fn review_md_775feba5(extra: Value) -> Value {
        let mut md = json!({
            "hold": HOLD_775FEBA5,
            "authority_role": "platform-admin",
            "agent_executor_provenance": "advisory",
            "agent_profile": "reviewer",
        });
        for (k, v) in extra.as_object().into_iter().flatten() {
            md[k] = v.clone();
        }
        md
    }

    /// The yard of 775feba5's sequence: the struck, held car (its builder
    /// run stamped), the red train that carried it alone, its red gate.
    fn yard_775feba5(review_md: Value) -> Vec<Value> {
        let mut car = car("ready", review_md);
        car["metadata"]["red_trains"] = json!(1);
        car["metadata"]["agent_run"] = json!("57ea38f6-ae5d-4c59-9380-4364c247c074");
        vec![
            car,
            a_train(T9B5C1889, &[STRUCK_CAR]),
            train_gate_run(G3082DE78, T9B5C1889, "failed"),
        ]
    }

    fn diagnosis_775feba5() -> String {
        format!(
            "Red train 9b5c1889, gate-run {G3082DE78}: the train carried one car, 775feba5, and \
             failed on two tests the car does not touch. The strike is not the car's."
        )
    }

    /// THE DEFECT, replayed: the look that clears the LAST strike lifts
    /// the judged-red hold for the train it cleared, through the review
    /// step's merge door, and records what it lifted the way a bare
    /// release does. Every other key on the step stays.
    #[tokio::test]
    async fn a_strike_release_lifts_the_red_train_hold_for_the_train_it_cleared() {
        let s = stub(yard_775feba5(review_md_775feba5(json!({})))).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        struck_release(&wire, "fix/held", &diagnosis_775feba5())
            .await
            .expect("released");
        let car = s.packets.lock().unwrap()[0].clone();
        assert!(car["metadata"].get("red_trains").is_none(), "{car}");
        let md = &car["steps"][1]["metadata"];
        assert_eq!(
            boss_jobs::stranded::marked(md, "hold"),
            None,
            "the red-train hold for train 9b5c1889 is lifted with its strike: {md}"
        );
        let lifted = &md[crate::review_verdict::BARE_RELEASE];
        assert_eq!(lifted["hold"], json!(HOLD_775FEBA5), "{md}");
        assert_eq!(lifted["by"], json!("claude@algedonic.dev"), "{md}");
        assert_eq!(lifted["strike_release"], json!(true), "{md}");
        assert_eq!(md["authority_role"], json!("platform-admin"), "{md}");
        assert_eq!(md["agent_profile"], json!("reviewer"), "{md}");
        let puts = s.puts.lock().unwrap();
        assert_eq!(puts.len(), 2, "the strike, then the hold: {puts:?}");
        assert_eq!(puts[0].0, format!("/{STRUCK_CAR}/metadata"));
        assert_eq!(puts[1].0, format!("/{STRUCK_CAR}/steps/s-review/metadata"));
    }

    /// KEPT: a hold that is not the judged-red hold for a train this look
    /// cleared is not the look's to lift. The strike still clears; the
    /// review step is never written.
    #[tokio::test]
    async fn a_strike_release_leaves_every_other_hold_where_it_is() {
        let other_train = HOLD_775FEBA5.replace("9b5c1889", "0badc0de");
        for (extra, what) in [
            (json!({ "hold": "held for the restart" }), "a hand hold"),
            (
                json!({ "hold": "conductor re-judge at 29943365", "hold_sha": "29943365" }),
                "a review hold",
            ),
            (
                json!({ "hold_sha": "e76ef0f9" }),
                "the judged-red text bound to a head",
            ),
            (json!({ "hold": other_train }), "another train's red"),
            (
                json!({ "releaser": "emp-david" }),
                "a release reserved for a person",
            ),
        ] {
            let review_md = review_md_775feba5(extra);
            let s = stub(yard_775feba5(review_md.clone())).await;
            let wire = Wire::at(s.base.clone(), named()).unwrap();
            struck_release(&wire, "fix/held", &diagnosis_775feba5())
                .await
                .unwrap_or_else(|e| panic!("{what}: {e}"));
            let car = s.packets.lock().unwrap()[0].clone();
            assert!(car["metadata"].get("red_trains").is_none(), "{what}: {car}");
            assert_eq!(car["steps"][1]["metadata"], review_md, "{what}");
            assert_eq!(s.puts.lock().unwrap().len(), 1, "{what}: the strike alone");
        }
    }

    /// A HOLD WRITTEN WHILE THE LOOK WAS JUDGING STAYS (review 5d605949
    /// R1). The lift judged the old unbound judged-red hold, then awaited
    /// the bare-release authority; a hold, a head or a reservation
    /// written in that await is not the hold it judged, so it is never
    /// cleared: the review step reads exactly as that writer left it and
    /// only the strike's own write is sent. Before the repair the lift
    /// sent `hold: null` over a head-bound review hold and left its
    /// `hold_sha` standing beside no hold.
    #[tokio::test]
    async fn a_hold_written_while_the_look_judged_it_is_never_lifted() {
        for (over, what) in [
            (
                json!({ "hold": "conductor re-judge at new-head", "hold_sha": "new-head" }),
                "a review hold bound to a new head",
            ),
            (
                json!({ "hold_sha": "new-head" }),
                "the same text, now bound to a head",
            ),
            (
                json!({ "releaser": "emp-david" }),
                "a release reserved for a person",
            ),
            (
                json!({ "hold": "held for the restart" }),
                "a hand hold over the red-train hold",
            ),
        ] {
            let protocol = json!({"kind":"ship-a-change","version":7,"status":"active",
                "steps":[{"title":"review"}],"concurrent_review_md": over.clone()});
            let s =
                stub_with_protocol(yard_775feba5(review_md_775feba5(json!({}))), protocol).await;
            let wire = Wire::at(s.base.clone(), named()).unwrap();
            struck_release(&wire, "fix/held", &diagnosis_775feba5())
                .await
                .unwrap_or_else(|e| panic!("{what}: {e}"));
            let car = s.packets.lock().unwrap()[0].clone();
            assert!(car["metadata"].get("red_trains").is_none(), "{what}: {car}");
            let mut expected = review_md_775feba5(json!({}));
            for (k, v) in over.as_object().unwrap() {
                expected[k] = v.clone();
            }
            assert_eq!(car["steps"][1]["metadata"], expected, "{what}");
            let puts = s.puts.lock().unwrap();
            assert_eq!(puts.len(), 1, "{what}: the strike alone: {puts:?}");
        }

        // And the line names the hold that stands, not the one judged.
        let protocol = json!({"kind":"ship-a-change","version":7,"status":"active",
            "steps":[{"title":"review"}],"concurrent_review_md":
            { "hold": "conductor re-judge at new-head", "hold_sha": "new-head" }});
        let mut yard = yard_775feba5(review_md_775feba5(json!({})));
        yard[0]["metadata"]
            .as_object_mut()
            .unwrap()
            .remove("red_trains");
        let car = yard[0].clone();
        let s = stub_with_protocol(yard, protocol).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let line = lift_struck_hold(&wire, &car, &[T9B5C1889.into()], &Releaser::default())
            .await
            .expect("a hold that moved is a line, not an error");
        assert!(
            line.contains("changed") && line.contains("conductor re-judge at new-head"),
            "{line}"
        );
        assert!(s.puts.lock().unwrap().is_empty(), "nothing is written");
    }

    /// When a concurrent writer lands, against the lift's own calls.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Lands {
        /// While the bare-release authority reads the pinned protocol:
        /// after the hold was judged, before the lift's own re-read.
        AtTheAuthorityRead,
        /// As the lift's PATCH arrives, before the router reads the row:
        /// after every read the lift makes.
        AtTheLift,
    }

    /// [`lift_struck_hold`] on car 775feba5's review step, its strike
    /// already cleared, through the REAL jobs router over an in-memory
    /// store, so the merge door itself judges the lift (backlog
    /// df57ede3). A front on the same socket answers the pinned protocol,
    /// which the minimal router has no registry for, and lands `race`
    /// once, through that router, at the moment it names: `(when, on the
    /// review step rather than the car, the merge body)`. The answer, the
    /// review step's metadata after, and how many lifts were sent.
    async fn lifted_through_the_router(
        race: Option<(Lands, bool, Value)>,
    ) -> (Result<String>, Value, usize) {
        use axum::response::IntoResponse as _;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
        use tower::ServiceExt as _;
        let (app, car_id, step_id) =
            crate::rerail::tests::routed_car(json!({}), review_md_775feba5(json!({}))).await;
        let step_path = format!("/api/jobs/{car_id}/steps/{step_id}/metadata");
        let car_path = format!("/api/jobs/{car_id}/metadata");
        let raced = Arc::new(AtomicBool::new(false));
        let lifts = Arc::new(AtomicUsize::new(0));
        let sent = lifts.clone();
        let front = axum::Router::new().fallback(move |req: axum::extract::Request| {
            let (app, race, raced, lifts) =
                (app.clone(), race.clone(), raced.clone(), lifts.clone());
            let (step_path, car_path) = (step_path.clone(), car_path.clone());
            async move {
                let path = req.uri().path().to_string();
                let version = path
                    .strip_prefix("/api/workflows/ship-a-change/versions/")
                    .and_then(|v| v.parse::<i64>().ok());
                let is_lift = req.method() == axum::http::Method::PATCH && path == step_path;
                let now = if is_lift {
                    lifts.fetch_add(1, SeqCst);
                    Some(Lands::AtTheLift)
                } else {
                    version.map(|_| Lands::AtTheAuthorityRead)
                };
                if let Some((when, on_review, body)) = race
                    && now == Some(when)
                    && !raced.swap(true, SeqCst)
                {
                    let write = axum::http::Request::builder()
                        .method("PATCH")
                        .uri(if on_review { step_path } else { car_path })
                        .header("content-type", "application/json")
                        .header("x-boss-user", req.headers()["x-boss-user"].clone())
                        .body(axum::body::Body::from(body.to_string()))
                        .unwrap();
                    let landed = app.clone().oneshot(write).await.unwrap().status();
                    assert!(landed.is_success(), "the concurrent write lands: {landed}");
                }
                if let Some(version) = version {
                    return axum::Json(json!({"kind": "ship-a-change", "version": version,
                        "status": "active", "steps": [{"title": "review"}]}))
                    .into_response();
                }
                app.oneshot(req).await.unwrap().into_response()
            }
        });
        let wire = crate::rerail::tests::signed_wire(crate::rerail::tests::served(front).await);
        let car = wire.packet(&car_id).await.unwrap();
        let answer = lift_struck_hold(&wire, &car, &[T9B5C1889.into()], &Releaser::default()).await;
        let after = wire.packet(&car_id).await.unwrap();
        let review = step_after(&after, &step_id).unwrap()["metadata"].clone();
        (answer, review, sent.load(SeqCst))
    }

    /// The other direction, through the real router: a hold that still
    /// reads as judged IS lifted, with its record, and so is one beside
    /// which somebody wrote a key the lift never read.
    #[tokio::test]
    async fn the_real_door_lifts_the_red_train_hold_that_still_reads_as_judged() {
        for race in [
            None,
            Some((Lands::AtTheLift, true, json!({ "note": "beside it" }))),
        ] {
            let noted = race.is_some();
            let (answer, review, lifts) = lifted_through_the_router(race).await;
            let line = answer.expect("nothing the lift judged moved");
            assert!(line.contains("is lifted with it"), "{line}");
            assert_eq!(boss_jobs::stranded::marked(&review, "hold"), None);
            let record = &review[crate::review_verdict::BARE_RELEASE];
            assert_eq!(record["hold"], json!(HOLD_775FEBA5), "{review}");
            assert_eq!(record["strike_release"], json!(true), "{review}");
            assert_eq!(review.get("note").is_some(), noted, "{review}");
            assert_eq!(lifts, 1);
        }
    }

    /// THE LAST ROUND TRIP (backlog df57ede3). A hold written after the
    /// lift's own re-read, as its PATCH arrives, is not the hold it
    /// judged: the door answers 409 under the row lock, the step reads
    /// exactly as that writer left it, and the line names the 409 and the
    /// hold that stands. Sent as a plain merge, the lift erased each of
    /// these and recorded a release of a hold it never read.
    #[tokio::test]
    async fn a_hold_written_as_the_lift_arrives_is_kept_and_the_line_says_409() {
        let other_train = HOLD_775FEBA5.replace("9b5c1889", "0badc0de");
        for (over, stands) in [
            (
                json!({ "hold": "held for the restart" }),
                "held for the restart",
            ),
            (
                json!({ "hold": "conductor re-judge at new-head", "hold_sha": "new-head" }),
                "conductor re-judge at new-head at new-head",
            ),
            (json!({ "hold_sha": "new-head" }), "at new-head"),
            (json!({ "hold": other_train.clone() }), other_train.as_str()),
            (
                json!({ boss_jobs::car::OPERATOR_STOP: true }),
                HOLD_775FEBA5,
            ),
        ] {
            let (answer, review, lifts) =
                lifted_through_the_router(Some((Lands::AtTheLift, true, over.clone()))).await;
            assert_eq!(
                review,
                review_md_775feba5(over.clone()),
                "{over}: kept whole"
            );
            let line = answer.unwrap_or_else(|e| panic!("{over}: a moved hold is a line: {e:#}"));
            assert!(
                line.contains("409") && line.contains(stands),
                "{over}: {line}"
            );
            assert!(!line.contains("is lifted"), "{over}: {line}");
            assert_eq!(lifts, 1, "{over}: refused once, never retried");
        }
    }

    /// A reservation that lands as the lift arrives is the door's
    /// AUTHORITY refusal, asked before the fence: the hold and the
    /// reservation stand, and the error says the strikes are cleared
    /// already, because that write landed first.
    #[tokio::test]
    async fn a_reservation_written_as_the_lift_arrives_refuses_it_and_says_what_landed() {
        let over = json!({ boss_jobs::car::RELEASER: "emp-david" });
        let (answer, review, _) =
            lifted_through_the_router(Some((Lands::AtTheLift, true, over.clone()))).await;
        assert_eq!(review, review_md_775feba5(over), "kept whole");
        let why = format!("{:#}", answer.expect_err("the door refuses the actor"));
        assert!(
            why.contains("strikes are cleared") && why.contains("reserved for emp-david"),
            "{why}"
        );
    }

    /// WHY THE RE-READ STAYS. The fence compares the review step alone,
    /// and a strike is the CAR's own metadata: a red that strikes the car
    /// again while the authority is asked leaves the step as judged, so
    /// only the re-read sees it, and no lift is sent.
    #[tokio::test]
    async fn a_strike_landed_while_the_look_judged_it_keeps_the_hold() {
        let strike = json!({ crate::strike_release::KEY_REDS: 1 });
        let (answer, review, lifts) =
            lifted_through_the_router(Some((Lands::AtTheAuthorityRead, false, strike))).await;
        let line = answer.expect("a line, not an error");
        assert!(line.contains("1 red-train strike"), "{line}");
        assert_eq!(review, review_md_775feba5(json!({})));
        assert_eq!(lifts, 0, "no lift is sent");
    }

    /// BOTH RELEASE PATHS AGREE about who may lift the hold
    /// (`may_lift_bare`): the car's own builder run, which a bare release
    /// refuses (backlog b7b02024 car 3), clears the strikes on a look but
    /// does not lift the hold either way.
    #[tokio::test]
    async fn the_builder_run_lifts_the_red_train_hold_by_neither_release() {
        let builder = Releaser {
            run: Some("57ea38f6-ae5d-4c59-9380-4364c247c074".into()),
            agent_shell: true,
        };
        let review_md = review_md_775feba5(json!({}));
        let s = stub(yard_775feba5(review_md.clone())).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        crate::strike_release::release_struck(&wire, "fix/held", &diagnosis_775feba5(), &builder)
            .await
            .expect("the strike clears on the look");
        let car = s.packets.lock().unwrap()[0].clone();
        assert!(car["metadata"].get("red_trains").is_none(), "{car}");
        assert_eq!(car["steps"][1]["metadata"], review_md);
        let err = hold_as(&wire, "fix/held", None, &builder)
            .await
            .expect_err("the bare release refuses the builder run too");
        assert!(err.to_string().contains("the run that built"), "{err}");
        assert_eq!(s.puts.lock().unwrap().len(), 1, "the strike alone");
    }

    // ------------------------------------------------------------------
    // `boss step complete` — the generic completion (backlog d7d28a54)
    // ------------------------------------------------------------------

    /// The page-audit `measure` step, in the shape the live row
    /// declares it (infra/platform/workflows/page-audit.toml): three
    /// required markdown bodies, and a metadata block carrying the
    /// procedure and the agent's own keys — the keys a wholesale
    /// metadata PUT deletes.
    fn measure_step(status: &str) -> Value {
        json!({
            "id": "33333333-3333-3333-3333-333333333333",
            "spec_slug": "measure",
            "status": status,
            "assignee_id": "claude@algedonic.dev",
            "fields": [
                field("controls_md", "string", true),
                field("needs_md", "string", true),
                field("gaps_md", "string", true),
            ],
            "metadata": {
                "human_only": false,
                "authority_role": "platform-admin",
                "procedure": "Read the PAGE and the DEPARTMENT, and write the difference.",
                "agent_profile": "analyst",
            },
        })
    }

    fn given(pairs: &[(&str, &str)]) -> Vec<Given> {
        pairs
            .iter()
            .map(|(n, v)| Given {
                name: (*n).to_string(),
                value: (*v).to_string(),
            })
            .collect()
    }

    /// A value carries `=` of its own — a query, a branch, a probe line
    /// — so the split is on the FIRST one and never on the last.
    #[test]
    fn a_pair_splits_on_the_first_equals_and_a_nameless_one_is_refused() {
        assert_eq!(
            parse_pair("--field", "car=fix/a?x=1&y=2"),
            Ok(("car".to_string(), "fix/a?x=1&y=2".to_string()))
        );
        for bad in ["no-equals", "=value"] {
            let err = parse_pair("--field", bad).expect_err("refused");
            assert!(err.contains("--field takes `name=value`"), "{err}");
        }
    }

    /// HAZARD 2, the one the API does not guard: an undeclared key is
    /// stored beside the real fields and answers 204. Refused here BY
    /// NAME, and the refusal names what the row does declare so the
    /// next attempt is right.
    #[test]
    fn an_undeclared_field_is_refused_by_name_and_names_what_the_row_declares() {
        let err = field_writes(
            &measure_step("ready"),
            &given(&[("controls", "seven links")]),
        )
        .expect_err("refused");
        assert!(err.contains("no `controls` field"), "{err}");
        assert!(
            err.contains("controls_md (required string)") && err.contains("gaps_md"),
            "names the declared contract: {err}"
        );
        // And a step whose row declares nothing at all says so rather
        // than printing an empty list.
        let bare = json!({ "id": "s", "spec_slug": "build", "status": "ready", "metadata": {} });
        let err = field_writes(&bare, &given(&[("anything", "x")])).expect_err("refused");
        assert!(err.contains("it declares: nothing"), "{err}");
    }

    /// The same value twice is a silent overwrite, whichever flag it
    /// came from.
    #[test]
    fn the_same_field_given_twice_is_refused() {
        let err = field_writes(
            &measure_step("ready"),
            &given(&[("gaps_md", "one"), ("gaps_md", "two")]),
        )
        .expect_err("refused");
        assert!(err.contains("`gaps_md` was given twice"), "{err}");
    }

    /// Everything through argv is a string; the ROW decides the type.
    /// A `number` stored as `"3"` passes this verb and is refused at
    /// done by the API, one round trip later.
    #[test]
    fn a_value_is_typed_by_what_the_row_declares() {
        let f = |t: &str| Field {
            name: "n".into(),
            field_type: t.into(),
            required: false,
        };
        assert_eq!(coerce(&f("number"), "3.5"), Ok(json!(3.5)));
        assert_eq!(coerce(&f("integer"), "42"), Ok(json!(42)));
        assert_eq!(coerce(&f("boolean"), "true"), Ok(json!(true)));
        assert_eq!(coerce(&f("string"), "42"), Ok(json!("42")));
        // An unknown type spec is not guessed at — the text as given,
        // for the registry's own validator to judge.
        assert_eq!(coerce(&f("date"), "2026-09-19"), Ok(json!("2026-09-19")));

        let err = coerce(&f("number"), "seven").expect_err("refused");
        assert!(err.contains("is not a number"), "{err}");
        let err = coerce(&f("number"), "NaN").expect_err("refused");
        assert!(
            err.contains("is not a number"),
            "a non-finite is not a number: {err}"
        );
        let err = coerce(&f("boolean"), "yes").expect_err("refused");
        assert!(err.contains("`true` or `false`"), "{err}");
    }

    /// An enum value is checked against the row's set, and the refusal
    /// names the set — the same contract `boss triage` holds its
    /// disposition to, generalised.
    #[test]
    fn an_enum_value_outside_the_rows_set_is_refused_naming_the_set() {
        let decision = Field {
            name: "decision".into(),
            field_type: "approved|changes-requested".into(),
            required: true,
        };
        assert_eq!(coerce(&decision, "approved"), Ok(json!("approved")));
        let err = coerce(&decision, "accepted").expect_err("refused");
        assert!(
            err.contains("not a value `decision` declares")
                && err.contains("approved, changes-requested"),
            "{err}"
        );
    }

    /// A structured field takes JSON, and a broken one names the file
    /// door rather than leaving the caller fighting shell quoting.
    #[test]
    fn a_structured_field_takes_json_and_a_broken_one_names_the_file_door() {
        let questions = Field {
            name: "questions".into(),
            field_type: "array".into(),
            required: true,
        };
        assert_eq!(
            coerce(&questions, r#"[{"anchor":"a"}]"#),
            Ok(json!([{ "anchor": "a" }]))
        );
        let err = coerce(&questions, "[{anchor}]").expect_err("refused");
        assert!(err.contains("--field-file questions=<PATH>"), "{err}");
        let err = coerce(&questions, r#"{"anchor":"a"}"#).expect_err("an object is not an array");
        assert!(err.contains("is not a JSON array"), "{err}");
    }

    /// HAZARD 1: the contract is judged against the writes laid OVER
    /// the step's own metadata — the procedure and the agent keys stay,
    /// as the merge door leaves them.
    #[test]
    fn the_completion_keeps_the_steps_procedure_and_agent_keys() {
        let step = measure_step("ready");
        let writes = field_writes(
            &step,
            &given(&[
                ("controls_md", "seven links, three buttons"),
                ("needs_md", "in / working / out"),
                ("gaps_md", "1. no failure line on the queue read"),
            ]),
        )
        .expect("all three are declared");
        let stands = as_it_will_stand(&step, &writes);
        assert_eq!(
            stands["procedure"], "Read the PAGE and the DEPARTMENT, and write the difference.",
            "the merge keeps what the step already holds"
        );
        assert_eq!(stands["agent_profile"], "analyst");
        assert_eq!(stands["human_only"], false);
        assert_eq!(stands["gaps_md"], "1. no failure line on the queue read");
        contract_check(&step, &stands).expect("the row's contract is satisfied");
    }

    /// A completion short of a required field is refused HERE, in the
    /// registry's own words, rather than as a 422 the caller guesses
    /// against — the class `boss job file` was built to stop.
    #[test]
    fn a_missing_required_field_is_refused_before_the_round_trip() {
        let step = measure_step("ready");
        let writes =
            field_writes(&step, &given(&[("controls_md", "seven links")])).expect("declared");
        let err =
            contract_check(&step, &as_it_will_stand(&step, &writes)).expect_err("two are missing");
        assert!(
            err.contains("required field 'needs_md' is missing")
                && err.contains("required field 'gaps_md' is missing"),
            "names every missing field: {err}"
        );
        assert!(
            err.contains("--field-file <name>=<PATH>"),
            "names the door: {err}"
        );
    }

    /// Both flags read into one list: an argv value is trimmed, a
    /// file's bytes lose only the editor's final newline, and an
    /// emptied value is refused naming the quoting rule.
    #[test]
    fn the_two_flags_read_into_one_list_and_an_emptied_value_is_refused() {
        let dir = boss_testing::scratch::scratch_dir("boss-cli-step-field-file");
        let path = dir.join("gaps.md");
        boss_testing::scratch::write_file(&path, "1. the queue read has no failure line\n");
        let got = given_values(
            &["controls_md=  seven links ".to_string()],
            &[format!("gaps_md={}", path.display())],
        )
        .expect("both read");
        assert_eq!(
            got,
            given(&[
                ("controls_md", "seven links"),
                ("gaps_md", "1. the queue read has no failure line"),
            ])
        );
        let err = given_values(&["gaps_md=".to_string()], &[])
            .expect_err("an emptied value records nothing")
            .to_string();
        assert!(
            err.contains("SINGLE quotes") && err.contains("--field-file gaps_md="),
            "{err}"
        );
    }

    /// The whole verb against the stub: the PUT carries the merged
    /// metadata, the packet is read back, and the standing printed is
    /// the next step.
    #[tokio::test]
    async fn step_complete_merges_the_writes_and_confirms_by_reading_back() {
        let s = stub(vec![json!({
            "id": "0c4ff12b-1111-4000-8000-000000000001",
            "kind": "page-audit", "status": "open", "title": "Page audit: /it/queue",
            "metadata": { "route": "/it/queue", "department": "it" },
            "steps": [measure_step("ready"), step("file", "pending")],
        })])
        .await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        complete(
            &wire,
            "0c4ff12b",
            "measure",
            &given(&[
                ("controls_md", "seven links, three buttons, four reads"),
                ("needs_md", "in / working / out"),
                ("gaps_md", "1. the queue read paints empty on failure"),
            ]),
        )
        .await
        .expect("completed");

        let puts = s.puts.lock().unwrap();
        assert_eq!(puts.len(), 2, "one merge, then one status PUT: {puts:?}");
        let (path, merged) = &puts[0];
        assert!(
            path.ends_with("/33333333-3333-3333-3333-333333333333/metadata"),
            "the merge first: {path}"
        );
        assert_eq!(
            merged["gaps_md"],
            "1. the queue read paints empty on failure"
        );
        assert!(
            merged.get("agent_profile").is_none(),
            "only the writes travel: {merged}"
        );
        let (path, status) = &puts[1];
        assert!(
            path.ends_with("/33333333-3333-3333-3333-333333333333"),
            "{path}"
        );
        assert_eq!(*status, json!({ "status": "completed" }));
        drop(puts);
        // TWO writes, merge first (e39a9d2a, stage 2 of design
        // 93d2bddb): the decided end state refuses ANY metadata body on
        // the step PUT, so the fields go through the merge door and the
        // PUT carries the status alone. The window this opens — fields
        // written, step still open — is narrowed by `contract_check`
        // running before either write, so a completion the row would
        // refuse at done is refused here instead (see
        // `every_step_complete_refusal_happens_before_any_write`). And
        // the stored step is READ, not assumed.
        let after = s.packets.lock().unwrap();
        assert_eq!(after[0]["steps"][0]["status"], "completed");
        assert_eq!(
            after[0]["steps"][0]["metadata"]["procedure"],
            "Read the PAGE and the DEPARTMENT, and write the difference.",
            "the key that silently disappears: the STORED step still carries its procedure"
        );
        assert_eq!(after[0]["steps"][0]["metadata"]["agent_profile"], "analyst");
        assert_eq!(after[0]["steps"][0]["metadata"]["human_only"], false);
    }

    /// Every refusal happens BEFORE the write: an undeclared name, a
    /// missing required field, and a step that is not open each leave
    /// the stub with no PUT at all.
    #[tokio::test]
    async fn every_step_complete_refusal_happens_before_any_write() {
        let s = stub(vec![
            json!({
                "id": "0c4ff12b-1111-4000-8000-000000000001",
                "kind": "page-audit", "status": "open", "title": "Page audit: /it/queue",
                "metadata": {}, "steps": [measure_step("ready"), step("file", "pending")],
            }),
            json!({
                "id": "0c4ff12b-2222-4000-8000-000000000002",
                "kind": "page-audit", "status": "open", "title": "Page audit: /it/design",
                "metadata": {}, "steps": [measure_step("completed")],
            }),
        ])
        .await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();

        let err = complete(
            &wire,
            "0c4ff12b-1111-4000-8000-000000000001",
            "measure",
            &given(&[("controls", "x")]),
        )
        .await
        .expect_err("undeclared");
        assert!(err.to_string().contains("no `controls` field"), "{err}");

        let err = complete(
            &wire,
            "0c4ff12b-1111-4000-8000-000000000001",
            "measure",
            &given(&[("controls_md", "x")]),
        )
        .await
        .expect_err("short of the contract");
        assert!(err.to_string().contains("'gaps_md' is missing"), "{err}");

        let err = complete(
            &wire,
            "0c4ff12b-2222-4000-8000-000000000002",
            "measure",
            &[],
        )
        .await
        .expect_err("already completed");
        assert!(err.to_string().contains("`measure` is completed"), "{err}");

        assert!(s.puts.lock().unwrap().is_empty(), "nothing was written");
    }

    /// A 204 that changed nothing is a failure, not a completion — the
    /// same read-back `boss job patch` insists on.
    #[tokio::test]
    async fn a_step_complete_the_packet_does_not_reflect_is_a_failure() {
        let s = stub(vec![json!({
            "id": "0c4ff12b-1111-4000-8000-000000000001",
            "kind": "page-audit", "status": "open", "title": "Page audit: /it/queue",
            "metadata": {}, "steps": [measure_step("ready")],
        })])
        .await;
        s.drop_puts.store(true, std::sync::atomic::Ordering::SeqCst);
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let err = complete(
            &wire,
            "0c4ff12b",
            "measure",
            &given(&[("controls_md", "a"), ("needs_md", "b"), ("gaps_md", "c")]),
        )
        .await
        .expect_err("the packet does not hold it");
        assert!(err.to_string().contains("reads back as ready"), "{err}");
    }

    // ------------------------------------------------------------------
    // A draft-design RETRY (backlog 52eb2526, review 9c1fa178). The
    // merge precedes the status flip, so a refused flip leaves the
    // fields on the open step and the next attempt need not repeat
    // them. The design guard judges what will STAND, not what this
    // invocation happens to carry.
    // ------------------------------------------------------------------

    const DRAFT_ITEM: &str = "86fe25ad-1111-4000-8000-000000000001";
    const DRAFT_DESIGN: &str = "942dc0ac-2222-4000-8000-000000000002";

    /// backlog-item's open `draft-design`, its two fields as the row
    /// declares them, holding `stored` from an earlier attempt.
    fn drafting_item(stored: Value) -> Value {
        let mut design_id = field("design_id", "string", true);
        design_id["optional_when"] =
            json!({ "field": "disposition", "values": ["stale", "decline"] });
        json!({
            "id": DRAFT_ITEM, "kind": "backlog-item", "status": "open",
            "title": "An item at its draft", "metadata": {},
            "steps": [{
                "id": "44444444-4444-4444-4444-444444444444",
                "spec_slug": "draft-design", "kind": "task", "status": "ready",
                "fields": [
                    design_id,
                    field("disposition", "duplicate|filed|recorded|stale|decline", false),
                    field("evidence", "string", false),
                ],
                "metadata": stored,
            }],
        })
    }

    /// A design with one question, no `answers` edge, and its review in
    /// `review`.
    fn asking_design(review: &str) -> Value {
        json!({
            "id": DRAFT_DESIGN, "kind": "design-doc", "status": "open", "title": "A design",
            "metadata": {
                "no_open_questions": "false",
                "questions": [{ "anchor": "q1", "title": "Spend?", "proposal": "yes" }],
            },
            "steps": [{
                "id": "55555555-5555-5555-5555-555555555555",
                "spec_slug": "review", "kind": "review-design", "status": review,
                "metadata": {
                    "questions": [{ "anchor": "q1", "title": "Spend?", "proposal": "yes" }],
                },
            }],
        })
    }

    /// One `boss step complete <item> --step draft-design` against
    /// `stored`, and how many writes reached the wire.
    async fn retry_draft(
        stored: Value,
        review: &str,
        fields: &[(&str, &str)],
    ) -> (Result<()>, usize) {
        let s = stub(vec![drafting_item(stored), asking_design(review)]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let result = complete(&wire, DRAFT_ITEM, "draft-design", &given(fields)).await;
        let writes = s.puts.lock().unwrap().len();
        (result, writes)
    }

    /// THE FINDING (review 9c1fa178 of car 44a3d51e, F1's open half): a
    /// stored `recorded` was completed by a retry carrying no field,
    /// the design unread, and the row opened the build on that stored
    /// value — although the design had stopped qualifying, or never
    /// had. Every mix of stored and given fields is judged alike, and
    /// refused before any write.
    #[tokio::test]
    async fn a_retry_of_a_stored_recorded_draft_is_judged_against_the_design_as_it_stands() {
        let both = json!({ "design_id": DRAFT_DESIGN, "disposition": "recorded" });
        for (stored, fields) in [
            (both.clone(), vec![]),
            (both.clone(), vec![("design_id", DRAFT_DESIGN)]),
            (both.clone(), vec![("disposition", "recorded")]),
            (both.clone(), vec![("evidence", "942dc0ac decides it")]),
            (
                json!({ "design_id": DRAFT_DESIGN }),
                vec![("disposition", "recorded")],
            ),
            (
                json!({ "disposition": "recorded" }),
                vec![("design_id", DRAFT_DESIGN)],
            ),
        ] {
            let (result, writes) = retry_draft(stored.clone(), "ready", &fields).await;
            let err = result.expect_err("an undecided design records nothing");
            assert!(
                err.to_string().contains("has not decided yet") && err.to_string().contains("q1"),
                "{stored} + {fields:?}: {err}"
            );
            assert_eq!(writes, 0, "{stored} + {fields:?}: refused before any write");

            // THE CONTROL: the same retry against a design that has
            // decided completes.
            let (result, writes) = retry_draft(stored.clone(), "completed", &fields).await;
            result.unwrap_or_else(|e| panic!("{stored} + {fields:?}: {e}"));
            assert!(writes >= 1, "{stored} + {fields:?}: the status was written");
        }
    }

    /// The same shape under the other two checks. A stored `duplicate`
    /// or an ordinary draft owes its `design_id` too, so its retry is
    /// judged by the check its standing disposition names; and a retry
    /// that CHANGES the disposition is judged by the new one.
    #[tokio::test]
    async fn a_retry_is_judged_by_the_disposition_that_will_stand() {
        let recorded = json!({ "design_id": DRAFT_DESIGN, "disposition": "recorded" });
        for (stored, fields) in [
            (json!({ "design_id": DRAFT_DESIGN }), vec![]),
            (
                json!({ "design_id": DRAFT_DESIGN, "disposition": "filed" }),
                vec![],
            ),
            (recorded.clone(), vec![("disposition", "filed")]),
        ] {
            let (result, writes) = retry_draft(stored.clone(), "completed", &fields).await;
            let err = result.expect_err("its review would wait on an edge nobody wrote");
            assert!(
                err.to_string().contains("2c7dd4ab"),
                "{stored} + {fields:?}: {err}"
            );
            assert_eq!(writes, 0, "{stored} + {fields:?}");
        }
        // A stored duplicate naming a design that covers it completes,
        // with the id given again or not; the recorded check, which this
        // undecided design fails, does not apply to it.
        let duplicate = json!({ "design_id": DRAFT_DESIGN, "disposition": "duplicate" });
        for fields in [vec![], vec![("design_id", DRAFT_DESIGN)]] {
            let (result, _) = retry_draft(duplicate.clone(), "ready", &fields).await;
            result.unwrap_or_else(|e| panic!("duplicate + {fields:?}: {e}"));
        }
    }

    /// THE CONTROL, unchanged by the fix: `stale` and `decline` owe no
    /// `design_id` (7c0fd1e3), so an id an earlier attempt left on the
    /// step is evidence at most and does not hold the exit. An id this
    /// invocation GIVES is still judged, exactly as before.
    #[tokio::test]
    async fn an_exit_owing_no_design_is_not_judged_on_the_id_a_retry_found_stored() {
        for exit in ["stale", "decline"] {
            for stored in [
                json!({ "design_id": DRAFT_DESIGN, "disposition": "recorded" }),
                json!({ "design_id": DRAFT_DESIGN, "disposition": exit }),
                json!({}),
            ] {
                let (result, _) =
                    retry_draft(stored.clone(), "ready", &[("disposition", exit)]).await;
                result.unwrap_or_else(|e| panic!("{exit} over {stored}: {e}"));
            }
            let (result, writes) = retry_draft(
                json!({}),
                "ready",
                &[("disposition", exit), ("design_id", DRAFT_DESIGN)],
            )
            .await;
            let err = result.expect_err("a given id is judged as it always was");
            assert!(err.to_string().contains("2c7dd4ab"), "{exit}: {err}");
            assert_eq!(writes, 0, "{exit}");
        }
    }

    // ------------------------------------------------------------------
    // `boss step release` — the door for a step a dead executor left
    // claimed (backlog e871febf).
    // ------------------------------------------------------------------

    const HELD_RUN: &str = "18c1a43e-5fac-43c3-a482-d701fef18c65";
    const HELD_JOB: &str = "bd93d2be-8de3-4033-a81d-fef50b819b37";
    const HELD_STEP: &str = "7df63c47-b2ae-4060-bcad-7700739989fa";

    /// A claimed build step in the shape the live board holds one
    /// (packet bd93d2be, read 2026-09-22): active, held by
    /// `agent-claude`, carrying the agent block — with or without the
    /// run edge, which is the split this packet is about.
    fn claimed(status: &str, edge: Option<&str>) -> Value {
        let mut md = Map::new();
        md.insert("agent_model".into(), json!("opus-5[1m]"));
        md.insert("agent_profile".into(), json!("builder"));
        md.insert("authority_role".into(), json!("platform-admin"));
        if let Some(run) = edge {
            md.insert(boss_jobs::agent_runs::EDGE_KEY.into(), json!(run));
        }
        json!({
            "id": HELD_STEP, "spec_slug": "build", "kind": "task", "status": status,
            "assignee_id": "agent-claude", "metadata": Value::Object(md),
        })
    }

    fn held_packet(step: Value) -> Value {
        json!({
            "id": HELD_JOB, "kind": "backlog-item", "status": "open",
            "title": "No evidence the core is stabilising",
            "metadata": {},
            "steps": [
                json!({ "id": "s-triage", "spec_slug": "triage", "status": "completed", "metadata": {} }),
                step,
                json!({ "id": "s-closed", "spec_slug": "closed", "status": "pending", "metadata": {} }),
            ],
        })
    }

    /// `boss retire`'s tests (backlog 7506fced), a child of this module
    /// so they drive the verb against this stub and these fixtures.
    /// Declared HERE, beside the fixtures it uses, not at the module's
    /// head: car 5b6ed675 inserts a helper there, and the two
    /// declarations at one line conflicted on assembly (review 956f882f
    /// finding 3).
    mod retire;

    /// `boss step ask-human`'s tests (backlog bf04cfca), beside the
    /// same stub and fixtures for the same reason.
    mod ask_human;

    /// A decided review handed back keeps its verdict (backlog 6d28de49).
    mod returned_review;

    /// ONLY A CLAIMED STEP IS RELEASABLE. A `ready` step is already
    /// where a release puts one; writing the evidence anyway would
    /// record a takeover of work nobody held.
    #[test]
    fn releasable_takes_the_claimed_step_and_refuses_every_other_standing() {
        let held = held_packet(claimed("active", Some(HELD_RUN)));
        assert_eq!(
            releasable(&held, "build").expect("a claimed step is releasable")["id"],
            json!(HELD_STEP)
        );
        let free = held_packet(claimed("ready", None));
        let err = releasable(&free, "build").expect_err("nobody holds a ready step");
        assert!(
            err.contains("is ready") && err.contains("nothing to release"),
            "the refusal says what it is instead of releasing it: {err}"
        );
        let err = releasable(&held, "measure").expect_err("no such step");
        assert!(
            err.contains("no `measure` step") && err.contains("now at"),
            "and an unknown slug names where the packet stands: {err}"
        );
    }

    #[test]
    fn a_release_refusal_names_the_ready_step_of_the_same_slug() {
        let mut packet = held_packet(claimed("ready", None));
        packet["steps"].as_array_mut().expect("steps").insert(
            0,
            json!({"id": "former", "spec_slug": "build", "status": "completed"}),
        );
        let error = releasable(&packet, "build").expect_err("no active step");
        assert!(error.contains("`build` is ready"), "{error}");
    }

    /// THE CLEAR GOES THROUGH THE MERGE DOOR, AND IT HAS TO.
    /// `update_step` REFUSES a PUT that carries any metadata
    /// (e39a9d2a, pinned by
    /// `a_step_put_carrying_metadata_is_refused`; before that it
    /// carried `agent_run` forward on omission, b91a2103, which left
    /// the dead run pinned in silence). `PATCH .../steps/{id}/metadata`
    /// deletes it on an explicit null, and is the only door that can.
    #[test]
    fn the_release_patch_clears_the_edge_with_an_explicit_null_and_records_who_took_it() {
        let body = release_patch(
            &claimed("active", Some(HELD_RUN)),
            "the run died and left it claimed",
            Some("emp-david"),
            "2026-09-22T06:00:00Z",
        );
        assert_eq!(
            body[boss_jobs::agent_runs::EDGE_KEY],
            Value::Null,
            "an explicit null, not an omission — omission is refused by the PUT: {body}"
        );
        assert_eq!(
            body[RELEASED_KEY]["why"],
            json!("the run died and left it claimed")
        );
        assert_eq!(body[RELEASED_KEY]["from_run"], json!(HELD_RUN));
        assert_eq!(body[RELEASED_KEY]["by"], json!("emp-david"));
        assert_eq!(body[RELEASED_KEY]["at"], json!("2026-09-22T06:00:00Z"));
        // The holder it was taken FROM — not `by`, the verb's caller —
        // which the dispatcher's capability pick reads so the step does
        // not hash straight back to it (backlog ff0f0ff5).
        assert_eq!(
            body[RELEASED_KEY][boss_jobs::step_release::FROM],
            json!("agent-claude")
        );
        let md = json!({ RELEASED_KEY: body[RELEASED_KEY].clone() });
        assert_eq!(
            boss_jobs::step_release::released_from(&md),
            Some("agent-claude"),
            "the one reader the dispatcher uses reads what this verb writes"
        );
        // A step with NO edge — the population this packet measured —
        // releases the same way, and the record says the edge was
        // missing rather than leaving the reader to wonder.
        let bare = release_patch(
            &claimed("active", None),
            "why",
            None,
            "2026-09-22T06:00:00Z",
        );
        assert_eq!(bare[RELEASED_KEY]["from_run"], Value::Null);
        assert_eq!(
            bare[boss_jobs::agent_runs::EDGE_KEY],
            Value::Null,
            "the null is unconditional: clearing an absent key is a no-op, and branching \
             on it would be a second reading of the same fact"
        );
    }

    /// THE STATUS WRITE CARRIES NO METADATA, so it cannot undo the
    /// clear the PATCH just made: the PUT replaces metadata wholesale
    /// and omitting it keeps the stored document, which by then has no
    /// edge for the carry-forward to find.
    #[test]
    fn the_status_write_restores_exactly_what_the_claim_took() {
        let body = release_status();
        assert_eq!(body["status"], json!("ready"));
        assert_eq!(body["assignee_id"], Value::Null);
        assert!(
            body.get("metadata").is_none(),
            "nothing but the two fields a claim changed: {body}"
        );
    }

    /// A 204 IS A CLAIM. The read-back checks all four facts, and each
    /// one is a way the release can half-happen.
    #[test]
    fn the_read_back_refuses_a_release_that_only_half_took() {
        let mut freed = claimed("ready", None);
        freed["assignee_id"] = Value::Null;
        freed["metadata"][RELEASED_KEY] = json!({ "why": "the run died" });
        confirm_released(&freed, "the run died").expect("all four facts hold");

        let mut still_claimed = freed.clone();
        still_claimed["status"] = json!("active");
        assert!(
            confirm_released(&still_claimed, "the run died")
                .unwrap_err()
                .contains("active"),
            "a step that reads back active was not released"
        );

        let mut still_assigned = freed.clone();
        still_assigned["assignee_id"] = json!("agent-claude");
        assert!(
            confirm_released(&still_assigned, "the run died")
                .unwrap_err()
                .contains("agent-claude"),
            "a ready step still assigned is not handed back to the station"
        );

        // A blank holder is still a holder to the claim CAS, which
        // admits only NULL or the claimant — so it is refused here, and
        // named quoted so the blank is visible (backlog 6ef4a36b: the
        // jobs API now stores a blank release as NULL, so a blank read
        // back is a server that did not).
        let mut blank = freed.clone();
        blank["assignee_id"] = json!("");
        assert!(
            confirm_released(&blank, "the run died")
                .unwrap_err()
                .contains(r#""""#),
            "a blank holder reads back as a step nobody can claim"
        );

        let mut pinned = freed.clone();
        pinned["metadata"][boss_jobs::agent_runs::EDGE_KEY] = json!(HELD_RUN);
        assert!(
            confirm_released(&pinned, "the run died")
                .unwrap_err()
                .contains(boss_jobs::agent_runs::EDGE_KEY),
            "an edge that survived the clear is the b91a2103 no-op, and it is named"
        );

        let mut unrecorded = freed.clone();
        unrecorded["metadata"][RELEASED_KEY] = json!({ "why": "something else" });
        assert!(
            confirm_released(&unrecorded, "the run died")
                .unwrap_err()
                .contains("something else"),
            "and the reason read back must be the reason that was sent"
        );
    }

    #[tokio::test]
    async fn nomination_losing_a_real_claim_keeps_truthful_intent_and_holder_on_retry() {
        use boss_core::{
            job::{Job, JobStatus, Priority, Step, StepStatus, Subject},
            port::EventBus,
            publisher::DomainPublisher,
        };
        use boss_jobs::{InMemoryJobs, JobsRepository};
        use boss_policy_client::{Action, FakePolicyClient, Resource, Scope};
        let jobs = Arc::new(InMemoryJobs::new());
        let bus = boss_testing::RecordingEventBus::new();
        let event_bus: Arc<dyn EventBus> = bus.clone();
        let publisher = DomainPublisher::new(event_bus, "jobs");
        let policy = Arc::new(
            FakePolicyClient::builder()
                .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
                .allow("platform-admin", Action::Read, Resource::step(), Scope::All)
                .allow(
                    "platform-admin",
                    Action::Update,
                    Resource::step(),
                    Scope::All,
                )
                .allow(
                    "platform-admin",
                    Action::Update,
                    Resource::job(),
                    Scope::All,
                )
                .build(),
        );
        let state = boss_jobs::http::JobsApiState::minimal(
            jobs.clone(),
            bus,
            publisher,
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        );
        let mut job = Job::new(
            "backlog-item",
            Subject::new("custom", "nomination"),
            "Real nomination race",
            "emp-owner",
            Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 10, 5).unwrap(),
        );
        job.status = JobStatus::Open;
        jobs.create_job(&job).await.unwrap();
        let mut step = Step::new(job.id, "task", "Build", 0);
        step.spec_slug = Some("build".into());
        step.status = StepStatus::Ready;
        step.metadata = json!({"authority_role": "platform-admin", "agent_run": HELD_RUN});
        jobs.add_step(&step).await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let claim_url = format!("{base}/api/jobs/{}/steps/{}/claim", job.id, step.id);
        let claimed_metadata = Arc::new(Mutex::new(None));
        let captured = claimed_metadata.clone();
        let actual_jobs = jobs.clone();
        let actual_step = step.id;
        let app = boss_jobs::http::router(state).layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let claim_url = claim_url.clone();
                let captured = captured.clone();
                let actual_jobs = actual_jobs.clone();
                async move {
                    let after_intent = request.method() == reqwest::Method::PATCH
                        && request.uri().path().ends_with("/metadata");
                    let response = next.run(request).await;
                    if after_intent && response.status().is_success() {
                        let claimant = boss_policy_client::User {
                            id: "emp-claimant".into(),
                            role: "platform-admin".into(),
                            access_tier: boss_policy_client::AccessTier::Operator,
                            territory_account_ids: vec![],
                            direct_report_ids: vec![],
                            department: None,
                        };
                        let claim = reqwest::Client::new()
                            .post(&claim_url)
                            .header("x-boss-user", serde_json::to_string(&claimant).unwrap())
                            .json(&json!({}))
                            .send()
                            .await
                            .unwrap();
                        assert_eq!(claim.status(), reqwest::StatusCode::OK);
                        *captured.lock().unwrap() = Some(
                            actual_jobs
                                .get_step(&actual_step)
                                .await
                                .unwrap()
                                .unwrap()
                                .metadata,
                        );
                    }
                    response
                }
            },
        ));
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let wire = Wire::at(base, named()).unwrap();
        let result = nominate_step(
            &wire,
            &job.id.to_string(),
            "build",
            "agent-codex",
            "supported lane",
        )
        .await;
        let error = result.expect_err("the real claim must win");
        assert!(error.to_string().contains("409"), "{error}");
        let after = jobs.get_step(&step.id).await.unwrap().unwrap();
        assert_eq!(after.status, StepStatus::Active);
        assert_eq!(after.assignee_id.as_deref(), Some("emp-claimant"));
        assert_eq!(
            Some(after.metadata.clone()),
            *claimed_metadata.lock().unwrap(),
            "nomination preserves the claim's actual run-edge treatment"
        );
        assert_eq!(
            after.metadata["nomination_requested"]["why"],
            "supported lane"
        );
        assert_eq!(
            after.metadata["nomination_requested"]["assignee_id"],
            "agent-codex"
        );
        assert!(after.metadata.get("nominated").is_none());
        assert!(
            nominate_step(&wire, &job.id.to_string(), "build", "agent-codex", "retry")
                .await
                .is_err()
        );
        assert_eq!(
            jobs.get_step(&step.id).await.unwrap().unwrap().metadata,
            after.metadata
        );
        server.abort();
    }

    fn human_nomination_packet() -> Value {
        let mut step = claimed("ready", None);
        step["assignee_id"] = json!("emp-previous");
        step["metadata"]["human_only"] = json!("true");
        step["metadata"]["context_md"] = json!("Existing context");
        let mut packet = held_packet(step);
        packet["metadata"]["step_nominations"] = json!({
            "build": {"why": "previous intent"},
            "other": {"why": "other step's intent"}
        });
        packet
    }

    #[tokio::test]
    async fn nomination_routes_a_human_only_step_without_writing_its_record() {
        let packet = human_nomination_packet();
        let s = stub(vec![packet.clone()]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        nominate_step(&wire, "bd93d2be", "build", "emp-person", "human decision")
            .await
            .unwrap();
        let writes = s.puts.lock().unwrap();
        assert_eq!(writes.len(), 2);
        assert_eq!(writes[0].0, format!("/{HELD_JOB}/metadata/conditional"));
        let requested = &writes[0].1["patch"]["step_nominations"]["build"];
        assert_eq!(requested["assignee_id"], "emp-person");
        assert_eq!(requested["why"], "human decision");
        assert_eq!(requested["by"], wire.caller_id().unwrap());
        assert!(chrono::DateTime::parse_from_rfc3339(requested["at"].as_str().unwrap()).is_ok());
        assert_eq!(
            writes[1],
            (
                format!("/{HELD_JOB}/steps/{HELD_STEP}"),
                json!({"assignee_id": "emp-person"})
            )
        );
        let current = &s.packets.lock().unwrap()[0];
        assert_eq!(
            current["steps"][1]["metadata"],
            packet["steps"][1]["metadata"]
        );
        assert_eq!(current["steps"][1]["status"], "ready");
        assert_eq!(current["metadata"]["step_nominations"]["build"], *requested);
        assert_eq!(
            current["metadata"]["step_nominations"]["other"],
            packet["metadata"]["step_nominations"]["other"]
        );
    }

    #[tokio::test]
    async fn nomination_preserves_the_human_assignee_refusal_and_reports_recorded_intent() {
        let s = stub(vec![human_nomination_packet()]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let error = nominate_step(&wire, "bd93d2be", "build", "agent-codex", "ineligible")
            .await
            .unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("422"), "{message}");
        assert!(
            message.contains("only an active employee may be assigned"),
            "{message}"
        );
        assert!(
            message.contains("nomination intent was recorded"),
            "{message}"
        );
        let current = &s.packets.lock().unwrap()[0];
        assert_eq!(current["steps"][1]["assignee_id"], "emp-previous");
        assert_eq!(
            current["metadata"]["step_nominations"]["build"]["why"],
            "ineligible"
        );
    }

    #[tokio::test]
    async fn nomination_refuses_to_overwrite_a_concurrent_intent_for_another_step() {
        let s = stub_with_protocol(
            vec![human_nomination_packet()],
            json!({"concurrent_nomination": true}),
        )
        .await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let error = nominate_step(&wire, "bd93d2be", "build", "emp-person", "human decision")
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("409"));
        assert_eq!(s.puts.lock().unwrap().len(), 1);
        let current = &s.packets.lock().unwrap()[0];
        assert_eq!(
            current["metadata"]["step_nominations"]["other"]["why"],
            "landed concurrently"
        );
        assert_eq!(current["steps"][1]["assignee_id"], "emp-previous");
    }

    #[tokio::test]
    async fn nomination_preserves_status_run_and_records_the_requested_reason() {
        let s = stub(vec![held_packet(claimed("ready", Some(HELD_RUN)))]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        nominate_step(
            &wire,
            "bd93d2be",
            "build",
            "agent-codex",
            "supported executor lane",
        )
        .await
        .unwrap();
        let writes = s.puts.lock().unwrap();
        assert_eq!(writes.len(), 2);
        assert_eq!(
            writes[0].1["nomination_requested"]["why"],
            "supported executor lane"
        );
        assert_eq!(writes[1].1, json!({"assignee_id": "agent-codex"}));
        let current = &s.packets.lock().unwrap()[0]["steps"][1];
        assert_eq!(current["status"], "ready");
        assert_eq!(
            current["metadata"][boss_jobs::agent_runs::EDGE_KEY],
            HELD_RUN
        );
    }

    #[tokio::test]
    async fn nomination_refuses_nonready_and_blank_requests_before_writes() {
        for status in ["active", "pending", "completed", "skipped"] {
            let s = stub(vec![held_packet(claimed(status, Some(HELD_RUN)))]).await;
            let wire = Wire::at(s.base.clone(), named()).unwrap();
            assert!(
                nominate_step(&wire, "bd93d2be", "build", "agent-codex", "why")
                    .await
                    .is_err()
            );
            assert!(s.puts.lock().unwrap().is_empty());
        }
        let s = stub(vec![held_packet(claimed("ready", Some(HELD_RUN)))]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        for (assignee, why) in [(" ", "why"), ("agent-codex", " ")] {
            assert!(
                nominate_step(&wire, "bd93d2be", "build", assignee, why)
                    .await
                    .is_err()
            );
        }
        assert!(s.puts.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn nomination_refuses_a_silent_assignment_noop() {
        for packet in [
            held_packet(claimed("ready", Some(HELD_RUN))),
            human_nomination_packet(),
        ] {
            let s = stub(vec![packet]).await;
            s.drop_puts.store(true, std::sync::atomic::Ordering::SeqCst);
            let wire = Wire::at(s.base.clone(), named()).unwrap();
            let err = nominate_step(&wire, "bd93d2be", "build", "emp-person", "why")
                .await
                .unwrap_err();
            assert!(err.to_string().contains("readback"), "{err}");
        }
    }

    /// THE WHOLE VERB against the stub: one PATCH, one PUT, and the
    /// stored step read back free — the stub models the server's own
    /// carry-forward, so a PUT-only release fails this test exactly as
    /// it would fail live.
    #[tokio::test]
    async fn step_release_hands_a_stranded_step_back_to_the_station() {
        let s = stub(vec![held_packet(claimed("active", Some(HELD_RUN)))]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        release_step(
            &wire,
            "bd93d2be",
            "build",
            "the run that claimed it died (e871febf)",
            None,
        )
        .await
        .expect("released");

        let puts = s.puts.lock().unwrap();
        assert_eq!(
            puts.len(),
            2,
            "one metadata PATCH, then one status PUT: {puts:?}"
        );
        assert!(
            puts[0].0.ends_with("/metadata"),
            "the clear goes first: {puts:?}"
        );
        assert_eq!(puts[0].1[boss_jobs::agent_runs::EDGE_KEY], Value::Null);
        assert!(puts[1].1.get("metadata").is_none(), "{puts:?}");
        drop(puts);

        let step = s.packets.lock().unwrap()[0]["steps"][1].clone();
        assert_eq!(step["status"], json!("ready"));
        assert_eq!(step["assignee_id"], Value::Null);
        assert!(
            step["metadata"]
                .get(boss_jobs::agent_runs::EDGE_KEY)
                .is_none(),
            "the dead run is no longer named: {step}"
        );
        assert_eq!(
            step["metadata"][RELEASED_KEY]["why"],
            json!("the run that claimed it died (e871febf)")
        );
        assert_eq!(
            step["metadata"]["agent_model"],
            json!("opus-5[1m]"),
            "and the agent block rides through, so the inbox hands it out again: {step}"
        );
    }

    /// REFUSED BEFORE ANY WRITE: a blank reason, and a step nobody
    /// holds. The reason is the whole artifact a release leaves.
    #[tokio::test]
    async fn a_blank_reason_and_an_unheld_step_are_refused_before_the_first_write() {
        let s = stub(vec![held_packet(claimed("ready", None))]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let err = release_step(&wire, "bd93d2be", "build", "   ", None)
            .await
            .expect_err("blank");
        assert!(err.to_string().contains("--why is blank"), "{err}");
        let err = release_step(&wire, "bd93d2be", "build", "a reason", None)
            .await
            .expect_err("nobody holds it");
        assert!(err.to_string().contains("nothing to release"), "{err}");
        assert!(s.puts.lock().unwrap().is_empty(), "nothing was written");
    }

    // ------------------------------------------------------------------
    // A claimed step exits by naming its claim (backlog 7b5195ea)
    // ------------------------------------------------------------------

    const CLAIM: &str = "5b0f3c1e-8f2a-4f0e-9a51-3d2c1b0a9f8e";

    /// `claimed` holding a robots-pool claim, as agent-run v11's
    /// `building` holds one from its claim on.
    fn with_claim(mut step: Value, id: Value) -> Value {
        step["metadata"][boss_jobs::flow_resources::TOKEN_KEY] =
            json!({ "id": id, "lease_until": "2026-11-08T08:00:00Z" });
        step
    }

    /// The status PUT each verb sent: the last write the stub saw.
    fn status_put(s: &Stub) -> Value {
        s.puts
            .lock()
            .unwrap()
            .iter()
            .rfind(|(path, _)| !path.ends_with("/metadata"))
            .map(|(_, body)| body.clone())
            .expect("a status PUT was sent")
    }

    /// THE DEADLOCK OF 2026-11-08: four finished runs could not end
    /// their `building` because neither verb named the claim, and the
    /// stub refuses that exit exactly as the server does. Each verb now
    /// reads the id off the step it already fetched and sends it.
    #[tokio::test]
    async fn complete_and_release_name_the_claim_the_step_holds() {
        let held = with_claim(claimed("active", Some(HELD_RUN)), json!(CLAIM));
        let s = stub(vec![held_packet(held.clone())]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        complete(&wire, "bd93d2be", "build", &[])
            .await
            .expect("the claimed step completes");
        assert_eq!(
            status_put(&s),
            json!({ "status": "completed", boss_jobs::flow_resources::EXIT_CLAIM_KEY: CLAIM })
        );

        let s = stub(vec![held_packet(held)]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        release_step(&wire, "bd93d2be", "build", "the run died (7b5195ea)", None)
            .await
            .expect("the claimed step is released");
        assert_eq!(
            status_put(&s),
            json!({ "status": "ready", "assignee_id": null,
                    boss_jobs::flow_resources::EXIT_CLAIM_KEY: CLAIM })
        );
    }

    /// A step that holds no claim sends no claim — the body is what it
    /// always was.
    #[tokio::test]
    async fn a_step_holding_no_claim_sends_none() {
        let s = stub(vec![held_packet(claimed("active", Some(HELD_RUN)))]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        complete(&wire, "bd93d2be", "build", &[])
            .await
            .expect("completes");
        assert_eq!(status_put(&s), json!({ "status": "completed" }));

        let s = stub(vec![held_packet(claimed("active", Some(HELD_RUN)))]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        release_step(&wire, "bd93d2be", "build", "a reason", None)
            .await
            .expect("released");
        assert_eq!(
            status_put(&s),
            json!({ "status": "ready", "assignee_id": null })
        );
    }

    /// A claim the verb cannot name (its id is not a string) is still
    /// refused by the server, and the refusal reaches the operator
    /// WHOLE — where the id lives and that the lease is the only other
    /// release — not a status code to go and re-derive.
    #[tokio::test]
    async fn a_refused_exit_is_printed_whole() {
        let unnamed = with_claim(claimed("active", Some(HELD_RUN)), json!(7));
        let s = stub(vec![held_packet(unnamed)]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let err = complete(&wire, "bd93d2be", "build", &[])
            .await
            .expect_err("no claim id to name");
        assert!(
            format!("{err:#}").contains(boss_jobs::flow_resources::EXIT_REFUSAL),
            "{err:#}"
        );
    }

    // ------------------------------------------------------------------
    // `boss step unname` — a READY nomination handed back to its
    // station's admission queue (backlog b42b4a8c).
    // ------------------------------------------------------------------

    const JOB_A: &str = "a1a1a1a1-0000-4000-8000-000000000001";
    const JOB_B: &str = "b2b2b2b2-0000-4000-8000-000000000002";
    const STEP_A: &str = "a1a1a1a1-5555-4000-8000-000000000011";
    const STEP_B: &str = "b2b2b2b2-5555-4000-8000-000000000022";
    const LIVE_RUN: &str = "c3c3c3c3-0000-4000-8000-000000000003";
    const UNNAME_WHY: &str =
        "work sits at its station's admission queue, not at a name (e1eaf72b, b42b4a8c)";

    /// The agents registry as `/api/agents` answers it: the stub serves
    /// these rows off its protocol definition.
    fn with_agents() -> Value {
        json!({"kind":"ship-a-change","version":7,"status":"active","steps":[{"title":"review"}],
               "release_actor_rows":[
                   {"id":"agent-claude","aliases":["claude@algedonic.dev"]},
                   {"id":"agent-codex","aliases":["codex@algedonic.dev"]}]})
    }

    /// One open backlog-item whose `slug` step stands `status`, named to
    /// `holder`, with or without a run edge — the shape the matchmaker
    /// left ~1078 of them in (b42b4a8c's triage, 2026-11-12).
    fn nominated(
        job: &str,
        step: &str,
        slug: &str,
        status: &str,
        holder: &str,
        edge: Option<&str>,
    ) -> Value {
        let mut md = Map::new();
        md.insert("agent_model".into(), json!("opus-5-5"));
        md.insert("authority_role".into(), json!("platform-admin"));
        if let Some(run) = edge {
            md.insert(boss_jobs::agent_runs::EDGE_KEY.into(), json!(run));
        }
        json!({
            "id": job, "kind": "backlog-item", "status": "open", "title": "an item",
            "metadata": {},
            "steps": [
                { "id": format!("{job}-filed"), "spec_slug": "filed", "status": "completed",
                  "assignee_id": holder, "metadata": {} },
                { "id": step, "spec_slug": slug, "kind": "task", "status": status,
                  "assignee_id": holder, "metadata": Value::Object(md) },
            ],
        })
    }

    fn unname_args(holder: &str) -> UnnameArgs {
        UnnameArgs {
            kind: Some("backlog-item".into()),
            step: None,
            holder: holder.into(),
            packet: None,
            why: UNNAME_WHY.into(),
            dry_run: false,
            limit: None,
        }
    }

    fn step_of(s: &Stub, job: &str, step: &str) -> Value {
        s.packets
            .lock()
            .unwrap()
            .iter()
            .find(|p| p["id"] == job)
            .and_then(|p| p["steps"].as_array())
            .and_then(|steps| steps.iter().find(|x| x["id"] == step))
            .cloned()
            .expect("the fixture holds the step")
    }

    /// THE WHOLE VERB against the stub: a ready step named to the holder
    /// goes back to its station — one merge, one assignee-only PUT — and
    /// reads back unassigned, still ready, with the reason and the holder
    /// it was taken FROM on the record.
    #[tokio::test]
    async fn a_ready_nominated_step_is_unnamed_and_reads_back() {
        let s = stub_with_protocol(
            vec![nominated(
                JOB_A,
                STEP_A,
                "build",
                "ready",
                "agent-claude",
                None,
            )],
            with_agents(),
        )
        .await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let done = unname_steps(&wire, &unname_args("agent-claude"))
            .await
            .expect("unnamed");
        assert_eq!(done.unnamed.len(), 1, "{done:?}");
        assert!(
            done.refused.is_empty() && done.skipped.is_empty(),
            "{done:?}"
        );
        assert_eq!(
            done.cohort.get(&(
                "backlog-item".to_string(),
                "build".to_string(),
                "agent-claude".to_string()
            )),
            Some(&1),
            "the completed `filed` step is history, not cohort: {done:?}"
        );

        let puts = s.puts.lock().unwrap().clone();
        assert_eq!(puts.len(), 2, "one merge, one PUT: {puts:?}");
        assert!(
            puts[0].0.ends_with("/metadata"),
            "the merge first: {puts:?}"
        );
        assert_eq!(
            puts[1].1,
            json!({ "assignee_id": null }),
            "the PUT names no status: a ready step is already where it goes"
        );

        let step = step_of(&s, JOB_A, STEP_A);
        assert_eq!(step["status"], json!("ready"));
        assert_eq!(step["assignee_id"], Value::Null);
        assert_eq!(step["metadata"][RELEASED_KEY]["why"], json!(UNNAME_WHY));
        assert_eq!(
            step["metadata"][RELEASED_KEY][boss_jobs::step_release::FROM],
            json!("agent-claude")
        );
        assert_eq!(
            step["metadata"][RELEASED_KEY]["by"],
            json!("claude@algedonic.dev")
        );
        assert_eq!(
            step["metadata"]["agent_model"],
            json!("opus-5-5"),
            "the agent block rides through for the next executor: {step}"
        );
    }

    /// A CLAIMED step is not a nomination: somebody holds it, and
    /// handing it back is `boss step release`'s, on the operator's
    /// reading of the run. Refused, named, and nothing written.
    #[tokio::test]
    async fn an_active_step_is_refused_as_release_s_job() {
        let s = stub_with_protocol(
            vec![nominated(
                JOB_A,
                STEP_A,
                "build",
                "active",
                "agent-claude",
                Some(HELD_RUN),
            )],
            with_agents(),
        )
        .await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let done = unname_steps(&wire, &unname_args("agent-claude"))
            .await
            .expect("a pass that refuses a step still answers");
        assert!(done.unnamed.is_empty(), "{done:?}");
        assert_eq!(done.refused.len(), 1, "{done:?}");
        assert!(done.refused[0].contains("boss step release"), "{done:?}");
        assert!(s.puts.lock().unwrap().is_empty(), "nothing was written");
        assert_eq!(step_of(&s, JOB_A, STEP_A)["status"], json!("active"));
    }

    /// The holder is the cohort. Another holder's ready step is not
    /// this pass's — named by an alias, the holder is still the one
    /// agent the registry ties every spelling to.
    #[tokio::test]
    async fn a_step_named_to_another_holder_is_left_alone() {
        let s = stub_with_protocol(
            vec![
                nominated(JOB_A, STEP_A, "build", "ready", "agent-claude", None),
                nominated(JOB_B, STEP_B, "build", "ready", "agent-codex", None),
            ],
            with_agents(),
        )
        .await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let done = unname_steps(&wire, &unname_args("claude@algedonic.dev"))
            .await
            .expect("unnamed");
        assert_eq!(done.unnamed.len(), 1, "{done:?}");
        assert!(
            s.puts
                .lock()
                .unwrap()
                .iter()
                .all(|(p, _)| p.contains(JOB_A)),
            "only the holder's packet was written"
        );
        let other = step_of(&s, JOB_B, STEP_B);
        assert_eq!(other["assignee_id"], json!("agent-codex"));
        assert!(other["metadata"].get(RELEASED_KEY).is_none(), "{other}");
    }

    /// A ready step naming an OPEN run was dispatched and not yet
    /// claimed: an executor is on its way to it. Refused, naming the
    /// run. A run that has closed is no executor at all — that step is
    /// unnamed, and the dead edge goes with it as `from_run`.
    #[tokio::test]
    async fn a_live_run_edge_is_refused_and_a_dead_one_is_cleared() {
        let run = |status: &str| {
            json!({ "id": LIVE_RUN, "kind": "agent-run", "status": status,
                    "metadata": {}, "steps": [] })
        };
        let s = stub_with_protocol(
            vec![
                nominated(
                    JOB_A,
                    STEP_A,
                    "build",
                    "ready",
                    "agent-claude",
                    Some(LIVE_RUN),
                ),
                run("open"),
            ],
            with_agents(),
        )
        .await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let done = unname_steps(&wire, &unname_args("agent-claude"))
            .await
            .expect("answers");
        assert!(done.unnamed.is_empty(), "{done:?}");
        assert_eq!(done.refused.len(), 1, "{done:?}");
        assert!(
            done.refused[0].contains(LIVE_RUN),
            "names the run: {done:?}"
        );
        assert!(s.puts.lock().unwrap().is_empty(), "nothing was written");

        let s = stub_with_protocol(
            vec![
                nominated(
                    JOB_A,
                    STEP_A,
                    "build",
                    "ready",
                    "agent-claude",
                    Some(LIVE_RUN),
                ),
                run("closed"),
            ],
            with_agents(),
        )
        .await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let done = unname_steps(&wire, &unname_args("agent-claude"))
            .await
            .expect("unnamed");
        assert_eq!(done.unnamed.len(), 1, "{done:?}");
        let step = step_of(&s, JOB_A, STEP_A);
        assert!(
            step["metadata"]
                .get(boss_jobs::agent_runs::EDGE_KEY)
                .is_none(),
            "{step}"
        );
        assert_eq!(
            step["metadata"][RELEASED_KEY][boss_jobs::step_release::FROM_RUN],
            json!(LIVE_RUN)
        );
    }

    /// --dry-run judges exactly as the pass would and writes NOTHING —
    /// by cohort, and by one packet.
    #[tokio::test]
    async fn a_dry_run_writes_nothing() {
        let fixture = vec![nominated(
            JOB_A,
            STEP_A,
            "build",
            "ready",
            "agent-claude",
            None,
        )];
        let s = stub_with_protocol(fixture.clone(), with_agents()).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let mut args = unname_args("agent-claude");
        args.dry_run = true;
        let done = unname_steps(&wire, &args).await.expect("dry run");
        assert_eq!(done.unnamed.len(), 1, "would unname one: {done:?}");
        assert!(done.dry_run);
        args.kind = None;
        args.packet = Some(JOB_A.into());
        let one = unname_steps(&wire, &args)
            .await
            .expect("dry run, one packet");
        assert_eq!(one.unnamed.len(), 1, "{one:?}");
        assert!(s.puts.lock().unwrap().is_empty(), "nothing was written");
        assert_eq!(*s.packets.lock().unwrap(), fixture);
    }

    /// REFUSED BEFORE ANY READ OF THE COHORT: a blank reason, a holder
    /// the agents registry does not hold (a person's nomination is a
    /// person's to hand back), and a registry that cannot be read.
    #[tokio::test]
    async fn a_blank_reason_a_person_and_a_dark_registry_are_refused_before_writing() {
        let fixture = || {
            vec![nominated(
                JOB_A,
                STEP_A,
                "build",
                "ready",
                "emp-david",
                None,
            )]
        };
        let s = stub_with_protocol(fixture(), with_agents()).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let mut blank = unname_args("agent-claude");
        blank.why = "  ".into();
        let err = unname_steps(&wire, &blank).await.expect_err("blank");
        assert!(err.to_string().contains("--why is blank"), "{err}");
        let err = unname_steps(&wire, &unname_args("emp-david"))
            .await
            .expect_err("a person");
        assert!(err.to_string().contains("agents registry"), "{err}");
        assert!(s.puts.lock().unwrap().is_empty());

        let dark = stub(fixture()).await;
        let wire = Wire::at(dark.base.clone(), named()).unwrap();
        assert!(
            unname_steps(&wire, &unname_args("agent-claude"))
                .await
                .is_err(),
            "no registry is no evidence the holder is an agent"
        );
        assert!(dark.puts.lock().unwrap().is_empty());
    }

    /// --limit bounds a pass: of two named steps, one is taken.
    #[tokio::test]
    async fn a_limit_bounds_the_pass() {
        let s = stub_with_protocol(
            vec![
                nominated(JOB_A, STEP_A, "build", "ready", "agent-claude", None),
                nominated(JOB_B, STEP_B, "triage", "ready", "agent-claude", None),
            ],
            with_agents(),
        )
        .await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let mut args = unname_args("agent-claude");
        args.limit = Some(1);
        let done = unname_steps(&wire, &args).await.expect("unnamed");
        assert_eq!(done.unnamed.len(), 1, "{done:?}");
        assert_eq!(s.puts.lock().unwrap().len(), 2, "one step's two writes");
        args.limit = None;
        args.step = Some("triage".into());
        args.dry_run = true;
        let left = unname_steps(&wire, &args).await.expect("dry run");
        assert_eq!(left.unnamed.len(), 1, "--step narrows: {left:?}");
    }

    /// THE READ-BACK GUARD: a step this pass unnamed that reads back
    /// named again is a dispatcher still nominating — the matchmaker
    /// e1eaf72b retired — and is reported, not passed.
    #[test]
    fn a_step_named_again_after_the_pass_is_found() {
        let rows = [
            nominated(JOB_A, STEP_A, "build", "ready", "agent-codex", None),
            nominated(JOB_B, STEP_B, "build", "ready", "agent-claude", None),
        ];
        let mut free = rows[1].clone();
        free["steps"][1]["assignee_id"] = Value::Null;
        let touched = vec![STEP_A.to_string(), STEP_B.to_string()];
        assert_eq!(
            named_again(&[rows[0].clone(), free], &touched),
            vec![format!(
                "{} `build` named to agent-codex",
                crate::train::id8(JOB_A)
            )]
        );
        assert!(named_again(&rows[1..], &[]).is_empty());
    }

    /// The verb's shape on the command line: --holder is required (never
    /// every holder), and a pass names a packet kind or one packet.
    #[test]
    fn unname_takes_a_holder_and_a_kind_or_a_packet() {
        use clap::Parser;
        #[derive(clap::Parser)]
        struct T {
            #[command(subcommand)]
            action: StepAction,
        }
        let ok = [
            "t",
            "unname",
            "--holder",
            "agent-claude",
            "--kind",
            "backlog-item",
            "--why",
            "w",
        ];
        assert!(T::try_parse_from(ok).is_ok());
        let one = [
            "t",
            "unname",
            "--holder",
            "agent-claude",
            "--packet",
            "a1a1a1a1",
            "--why",
            "w",
        ];
        assert!(T::try_parse_from(one).is_ok());
        let no_holder = ["t", "unname", "--kind", "backlog-item", "--why", "w"];
        assert!(T::try_parse_from(no_holder).is_err(), "no holder");
        let no_cohort = ["t", "unname", "--holder", "agent-claude", "--why", "w"];
        assert!(
            T::try_parse_from(no_cohort).is_err(),
            "no kind and no packet"
        );
        let no_why = ["t", "unname", "--holder", "agent-claude", "--kind", "k"];
        assert!(T::try_parse_from(no_why).is_err(), "no reason");
    }
}

#[cfg(test)]
mod kind_field_tests {
    use super::*;

    fn step_types_fixture() -> Value {
        json!({"data": [
            {"kind": "checklist", "fields": [
                {"name": "items", "field_type": "array", "required": true}
            ]},
            {"kind": "task", "fields": []}
        ]})
    }

    /// The defect, in one assertion: a checklist step whose row names
    /// only its own fields still accepts `items`, because the API
    /// requires it.
    #[test]
    fn a_checklist_accepts_the_items_its_kind_requires() {
        let step = json!({
            "id": "11111111-1111-1111-1111-111111111111",
            "spec_slug": "measure",
            "kind": "checklist",
            "status": "ready",
            "fields": [
                {"name": "commits_ahead", "field_type": "string", "required": true}
            ]
        });
        let from_kind = kind_fields(&step_types_fixture(), "checklist");
        assert_eq!(
            from_kind.len(),
            1,
            "the registry declares items: {from_kind:?}"
        );

        let given = vec![
            Given {
                name: "commits_ahead".into(),
                value: "455".into(),
            },
            Given {
                name: "items".into(),
                value: "[{\"label\":\"drift measured\",\"checked\":true}]".into(),
            },
        ];
        let writes = field_writes_against(&step, &given, from_kind)
            .expect("the kind's required field is accepted");
        assert_eq!(writes["commits_ahead"], json!("455"));
        assert!(
            writes["items"].is_array(),
            "an `array` field is parsed as JSON, not stored as text: {:?}",
            writes["items"]
        );
    }

    /// The refusal that must SURVIVE: a name neither the row nor the
    /// kind declares is still refused. Widening the contract to the
    /// union must not widen it to everything — that guard is why a
    /// typo does not answer 204 and record an annotation nobody reads.
    #[test]
    fn a_name_neither_declares_is_still_refused() {
        let step = json!({
            "id": "11111111-1111-1111-1111-111111111111",
            "spec_slug": "measure",
            "kind": "checklist",
            "status": "ready",
            "fields": [{"name": "commits_ahead", "field_type": "string", "required": true}]
        });
        let from_kind = kind_fields(&step_types_fixture(), "checklist");
        let given = vec![Given {
            name: "committs_ahead".into(),
            value: "455".into(),
        }];
        let err =
            field_writes_against(&step, &given, from_kind).expect_err("a typo is still refused");
        assert!(err.contains("committs_ahead"), "{err}");
    }

    /// The row WINS on a collision: it may narrow what the kind leaves
    /// loose, and the row is the more specific contract.
    #[test]
    fn the_row_wins_when_both_declare_a_name() {
        let row = vec![Field {
            name: "items".into(),
            field_type: "string".into(),
            required: false,
        }];
        let kind = vec![Field {
            name: "items".into(),
            field_type: "array".into(),
            required: true,
        }];
        let merged = with_kind_fields(row, kind);
        assert_eq!(merged.len(), 1, "no duplicate entry: {merged:?}");
        assert_eq!(merged[0].field_type, "string", "the row's type stands");
    }

    /// A kind the registry does not know contributes nothing, rather
    /// than the verb inventing a contract one layer above the judge.
    #[test]
    fn an_unknown_kind_contributes_nothing() {
        assert!(kind_fields(&step_types_fixture(), "no-such-kind").is_empty());
        assert!(kind_fields(&json!({}), "checklist").is_empty());
    }
}

#[cfg(test)]
mod self_closing_tests {
    use super::*;

    fn alarm(finding: Option<&str>) -> Value {
        let mut md = serde_json::Map::new();
        if let Some(f) = finding {
            md.insert("estate_finding".into(), json!(f));
        }
        json!({ "id": "e1fea3b2-2ef7-4600-b96e-2214764373ba", "metadata": Value::Object(md) })
    }

    /// THE INCIDENT: routing a self-closing alarm to `build` took the
    /// step `estate.recover` completes, and the alarm outlived its
    /// condition by hours with nothing saying why.
    #[test]
    fn routing_a_self_closing_alarm_elsewhere_warns_and_names_what_it_takes_over() {
        let w = self_closing_warning(&alarm(Some("disk_tight:w-1")), "build")
            .expect("a self-closing alarm routed elsewhere is warned about");
        assert!(
            w.contains("disk_tight:w-1"),
            "the warning names the finding, so the reader knows which alarm: {w}"
        );
        assert!(
            w.contains("estate.recover"),
            "and the mechanism being taken over: {w}"
        );
        assert!(
            w.contains("stale"),
            "and the disposition that mechanism uses, which is what makes it checkable: {w}"
        );
        assert!(
            w.contains("If the finding is live"),
            "and says when routing it IS right, so the warning is not read as a refusal: {w}"
        );
    }

    /// THE CONTROLS, and there are two because the warning must not
    /// fire on ordinary triage — which is nearly every triage there is.
    /// A warning on every packet is noise, and noise becomes unread,
    /// which is the class this whole packet belongs to.
    #[test]
    fn an_ordinary_packet_is_not_warned_about() {
        assert_eq!(
            self_closing_warning(&alarm(None), "build"),
            None,
            "a packet carrying no estate_finding is not an alarm and is not the \
             recovery's to close"
        );
        assert_eq!(
            self_closing_warning(&json!({ "id": "x" }), "build"),
            None,
            "nor is one with no metadata at all"
        );
    }

    /// AND THE DISPOSITION THE RECOVERY ITSELF USES IS NOT A TAKEOVER.
    /// Reaching the same terminal by hand is the same outcome; warning
    /// there would be telling an operator off for agreeing.
    #[test]
    fn closing_it_stale_by_hand_is_not_taking_anything_over() {
        assert_eq!(
            self_closing_warning(&alarm(Some("disk_tight:w-1")), "stale"),
            None,
            "`stale` is the disposition estate.recover writes — a human writing it \
             reaches the same terminal, and nothing is lost"
        );
        assert!(
            self_closing_warning(&alarm(Some("disk_tight:w-1")), "duplicate").is_some(),
            "but any OTHER disposition skips the withdrawal terminals the recovery needs"
        );
    }
}

#[cfg(test)]
mod design_link_tests {
    use super::*;

    fn design(id: &str, answers: Option<&str>) -> Value {
        let mut md = serde_json::Map::new();
        if let Some(a) = answers {
            md.insert("answers".into(), json!(a));
        }
        json!({ "id": id, "metadata": Value::Object(md) })
    }

    const PACKET: &str = "6c2eba00-1111-4111-8111-111111111111";
    const OTHER: &str = "dd6d44b7-2222-4222-8222-222222222222";
    const DESIGN: &str = "f2cdff23-3333-4333-8333-333333333333";

    /// THE INCIDENT (2026-09-20): a design linked only by the step
    /// field. The rule follows the design's OWN edge, so it never
    /// fires, and the packet waits forever while the design leaves the
    /// reviewer's queue. David saw exactly that and reasonably
    /// concluded his review had been lost.
    #[test]
    fn a_design_carrying_no_answers_edge_is_refused_with_the_door_named() {
        let err = design_link_check(PACKET, &design(DESIGN, None))
            .expect_err("a design that names nobody cannot close this packet");
        assert!(
            err.contains("NOTHING follows"),
            "the refusal must say the link would be one NOTHING follows: {err}"
        );
        assert!(
            err.contains("boss design"),
            "and name the door that writes both representations: {err}"
        );
        assert!(
            err.contains("2c7dd4ab"),
            "and cite the measurement, so the next reader can check it: {err}"
        );
    }

    /// The other half of wrong: a design that answers a DIFFERENT
    /// packet. Linking it here would record a second, contradicting
    /// claim about what the design decides — and the other packet is
    /// the one that would close.
    #[test]
    fn a_design_answering_another_packet_is_refused_and_names_it() {
        let err = design_link_check(PACKET, &design(DESIGN, Some(OTHER)))
            .expect_err("a design pointed elsewhere cannot close this packet");
        assert!(
            err.contains(&OTHER[..8]),
            "the refusal names the packet the design actually answers: {err}"
        );
        assert!(
            err.contains(&PACKET[..8]),
            "and the one that would have waited forever: {err}"
        );
    }

    /// THE CONTROL. The correct pairing passes — without it the two
    /// refusals above would be satisfied by a check that refuses
    /// everything, which would make `boss design --answers` unusable.
    #[test]
    fn the_matching_pair_is_accepted() {
        design_link_check(PACKET, &design(DESIGN, Some(PACKET)))
            .expect("a design that answers this packet links fine");
    }

    fn design_doc(id: &str, answers: Option<&str>) -> Value {
        let mut d = design(id, answers);
        d["kind"] = json!("design-doc");
        d
    }

    /// A DUPLICATE NAMES A DESIGN THAT ANSWERS SOMETHING ELSE, and that
    /// is the whole point of it (backlog 2d3cbeb2): f5c1e556 is covered
    /// by bffc0aba, which answers another item. The link check above
    /// refuses exactly that pairing, so without this the procedure's
    /// own door would refuse the honest exit and leave the item where
    /// it sat. A design with no edge at all may cover it too — older
    /// designs were filed before `--answers` existed.
    #[test]
    fn a_duplicate_may_name_a_design_that_answers_another_packet() {
        covering_design_check(PACKET, &design_doc(DESIGN, Some(OTHER)))
            .expect("a design answering another item can cover this one");
        covering_design_check(PACKET, &design_doc(DESIGN, None))
            .expect("so can one that names no item");
    }

    /// But a design that answers THIS packet is its answer, not a
    /// duplicate of it: closing on `duplicate` would withdraw the item
    /// while its own design waits for a review that was just skipped.
    #[test]
    fn a_duplicate_of_its_own_answer_is_refused() {
        let err = covering_design_check(PACKET, &design_doc(DESIGN, Some(PACKET)))
            .expect_err("the packet's own design is not a duplicate of it");
        assert!(err.contains("its answer"), "{err}");
        assert!(err.contains("without a disposition"), "{err}");
    }

    /// And the id must be a DESIGN — `design_id` is the field it lands
    /// in, and a backlog-item id there would read as a design to every
    /// reader of the closed item.
    #[test]
    fn a_duplicate_naming_a_packet_that_is_not_a_design_is_refused() {
        let mut not_a_design = design(OTHER, None);
        not_a_design["kind"] = json!("backlog-item");
        let err = covering_design_check(PACKET, &not_a_design)
            .expect_err("a backlog-item is not a design");
        assert!(err.contains("backlog-item"), "{err}");
        assert!(err.contains("design-doc"), "{err}");
    }

    /// THE INCIDENT (backlog 52eb2526, measured 2026-11-28 by run
    /// 89c17cbe): 86fe25ad's only open decision is answered by CLOSED
    /// design 942dc0ac, which carries no `answers` edge because it
    /// answers several items. Completing draft-design with
    /// `disposition=recorded` was refused by the 2c7dd4ab link check,
    /// whose reason — design-review waiting forever on an edge nothing
    /// follows — does not hold for `recorded`: design-review reads
    /// `recorded` negatively and `build` opens on it, so nothing waits on
    /// the design's edge. The link lives on the item, in `design_id`.
    #[test]
    fn recorded_against_a_closed_design_with_no_answers_edge_is_accepted() {
        // 942dc0ac's own shape, read 2026-11-28: closed, outcome
        // published, its review completed with a resolution per question.
        let closed = decided_design(DESIGN, None, "closed");
        draft_design_check(PACKET, &closed, Some("recorded"))
            .expect("a design that already decides this item records it; build opens");
        // Open with its review completed, too: the build follows the
        // design's decision, and no review on this item reads its edge.
        draft_design_check(
            PACKET,
            &decided_design(DESIGN, None, "open"),
            Some("recorded"),
        )
        .expect("an open design whose review is decided records it as well");
        // And one whose edge names another item it also decides.
        draft_design_check(
            PACKET,
            &decided_design(DESIGN, Some(OTHER), "open"),
            Some("recorded"),
        )
        .expect("a design answering another item may decide this one too");
    }

    /// A design-doc with a question and a review step in `review_status`.
    /// `closed` is the published terminal 942dc0ac reached.
    fn design_with_a_question(status: &str, review_status: &str) -> Value {
        let mut d = design_doc(DESIGN, None);
        d["status"] = json!(status);
        d["metadata"]["no_open_questions"] = json!("false");
        d["metadata"]["questions"] =
            json!([{ "anchor": "q1", "title": "Spend money?", "proposal": "yes" }]);
        let resolutions = if review_status == "completed" {
            json!([{ "anchor": "q1", "decision": "accept" }])
        } else {
            json!([])
        };
        d["steps"] = json!([
            { "spec_slug": "drafted", "status": "completed" },
            { "spec_slug": "review", "status": review_status,
              "metadata": { "questions": d["metadata"]["questions"].clone(),
                            "resolutions": resolutions } },
        ]);
        d
    }

    fn decided_design(id: &str, answers: Option<&str>, status: &str) -> Value {
        let mut d = design_with_a_question(status, "completed");
        d["id"] = json!(id);
        if let Some(a) = answers {
            d["metadata"]["answers"] = json!(a);
        }
        if status == "closed" {
            d["metadata"]["outcome"] = json!("published");
        }
        d
    }

    /// REVIEW 7567d654 F1: `recorded` means the named design already
    /// DECIDES the item (draft_records writes it only for a design that
    /// asks no question, ac141c99). A design whose question its decider
    /// has not answered decides nothing yet, and accepting it opened the
    /// build on that question while this item's design-review never
    /// opened. Refused, naming the open anchor.
    #[test]
    fn recorded_against_a_design_with_an_undecided_question_is_refused() {
        for review in ["ready", "active", "pending"] {
            let err = draft_design_check(
                PACKET,
                &design_with_a_question("open", review),
                Some("recorded"),
            )
            .expect_err("an undecided design decides nothing");
            assert!(
                err.contains("q1"),
                "{review}: names the open question: {err}"
            );
            assert!(err.contains("not decided"), "{review}: {err}");
        }
    }

    /// REVIEW 7567d654 F1, the closed half: a design closed without
    /// reaching `published` — the four stale-closed designs on the
    /// record, review/fold/published all skipped — was cancelled, not
    /// decided. So was one whose status the read did not carry: no
    /// status is not a pass.
    #[test]
    fn recorded_against_a_closed_unpublished_design_is_refused() {
        let mut cancelled = design_with_a_question("closed", "skipped");
        cancelled["metadata"]["stale_reason"] = json!("superseded");
        let err = draft_design_check(PACKET, &cancelled, Some("recorded"))
            .expect_err("a cancelled design decided nothing");
        assert!(err.contains("published"), "{err}");
        // Even one that asks no question: closing it did not publish it.
        let mut quiet = design_doc(DESIGN, None);
        quiet["status"] = json!("closed");
        quiet["metadata"]["no_open_questions"] = json!("true");
        quiet["metadata"]["questions"] = json!([]);
        let err = draft_design_check(PACKET, &quiet, Some("recorded"))
            .expect_err("closed is not published");
        assert!(err.contains("published"), "{err}");
        let mut unknown = decided_design(DESIGN, None, "open");
        if let Some(o) = unknown.as_object_mut() {
            o.remove("status");
        }
        draft_design_check(PACKET, &unknown, Some("recorded"))
            .expect_err("a design whose status was not read cannot be judged decided");
    }

    /// THE CONTROL for F1: a design that asks no question — the ac141c99
    /// shape `boss design --no-questions` files, whose review never
    /// opens — decides by what it records, so it is accepted while open.
    #[test]
    fn recorded_against_a_design_that_asks_no_question_is_accepted() {
        let mut d = design_doc(DESIGN, None);
        d["status"] = json!("open");
        d["metadata"]["no_open_questions"] = json!("true");
        d["metadata"]["questions"] = json!([]);
        d["steps"] = json!([
            { "spec_slug": "drafted", "status": "completed" },
            { "spec_slug": "review", "status": "pending" },
        ]);
        draft_design_check(PACKET, &d, Some("recorded"))
            .expect("a design asking nothing has decided what it records");
        // But the flag alone, beside a question, is not that shape
        // (backlog 5932204e): the question still waits for its decider.
        d["metadata"]["questions"] =
            json!([{ "anchor": "q1", "title": "Spend money?", "proposal": "yes" }]);
        draft_design_check(PACKET, &d, Some("recorded"))
            .expect_err("a contradictory flag does not hide a question");
    }

    /// But `recorded` still names a DESIGN: `design_id` is what every
    /// reader of the item takes as the design that decided it.
    #[test]
    fn recorded_naming_a_packet_that_is_not_a_design_is_refused() {
        let mut not_a_design = design(OTHER, None);
        not_a_design["kind"] = json!("backlog-item");
        let err = draft_design_check(PACKET, &not_a_design, Some("recorded"))
            .expect_err("a backlog-item is not a design");
        assert!(err.contains("backlog-item"), "{err}");
        assert!(err.contains("design-doc"), "{err}");
    }

    /// THE CONTROL: `filed` (and an absent disposition) opens
    /// design-review, whose closing rule follows the design's edge, so
    /// the 2c7dd4ab refusal still stands for both.
    #[test]
    fn filed_with_no_answers_edge_is_still_refused() {
        for disposition in [Some("filed"), None] {
            let err = draft_design_check(PACKET, &design_doc(DESIGN, None), disposition)
                .expect_err("a filed draft's review would wait on an edge nobody wrote");
            assert!(err.contains("2c7dd4ab"), "{disposition:?}: {err}");
        }
    }
}

#[cfg(test)]
mod landed_review_tests {
    use super::*;

    const BUILDER: &str = "0b1d2c3e-0000-4000-8000-00000000000b";
    const REVIEWER: &str = "5eed5eed-0000-4000-8000-000000000000";

    /// A landed car owing its review, the step carrying `step_md` (the
    /// `agent_run` a dispatch writes onto the step it claims).
    fn car(step_md: Value) -> Value {
        json!({
            "id": "aaaaaaaa-0000-4000-8000-000000000001",
            "kind": "ship-a-change",
            "metadata": { "branch": "fix/a", "merged": "true", "agent_run": BUILDER },
            "steps": [
                { "id": "s-lr", "spec_slug": "landed-review", "status": "active",
                  "metadata": step_md },
            ],
        })
    }

    /// THE INDEPENDENCE IS ON THE RECORD (backlog c851ed24, review
    /// fe7b1b1e F5). A landed car's review closes its item, and every
    /// agent signs `agent-claude`, so the actor proves nothing: the step
    /// must carry the run `boss dispatch` claimed it for, and that run
    /// must not be the one that BUILT the car — the same line `boss
    /// review` already draws for a held car (`review_verdict::vouches`).
    /// Every other step, and every other kind, is untouched.
    #[test]
    fn a_landed_review_completes_only_under_a_dispatched_run_that_did_not_build_the_car() {
        let ok = car(json!({ "agent_run": REVIEWER }));
        assert_eq!(landed_review_refusal(&ok, &ok["steps"][0]), None);

        let by_hand = car(json!({}));
        let why = landed_review_refusal(&by_hand, &by_hand["steps"][0])
            .expect("a hand completion with no dispatched run is refused");
        assert!(
            why.contains("boss dispatch aaaaaaaa --step landed-review"),
            "names the door: {why}"
        );

        let self_review = car(json!({ "agent_run": BUILDER }));
        let why = landed_review_refusal(&self_review, &self_review["steps"][0])
            .expect("the car's own builder run is refused");
        assert!(why.contains("built this car"), "{why}");

        let other_step = json!({ "spec_slug": "proven", "metadata": {} });
        assert_eq!(landed_review_refusal(&by_hand, &other_step), None);
        let mut item = by_hand.clone();
        item["kind"] = json!("backlog-item");
        assert_eq!(landed_review_refusal(&item, &item["steps"][0]), None);
    }
}
