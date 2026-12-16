//! Can a packet admitted under one protocol version be re-pinned to
//! the next one, automatically?
//!
//! **The problem.** A Job is an immutable envelope plus a protocol set
//! fixed at admission, and in-flight packets stay pinned to the version
//! they were admitted under. That is what makes protocols cheap to
//! edit — publishing v2 cannot disturb work already moving. But it also
//! means every edit strands its in-flight packets on the old version,
//! and the only remedies today are to wait them out or to convert each
//! one by hand.
//!
//! David, 2026-08-18: "we should be able to convert the jobs to the new
//! protocol. In fact, I think we should consider a job protocol
//! translation service. That could figure out whether a packet is
//! convertible from one protocol to the next automatically, for example
//! because the new protocol is strictly looser, and I think we may do
//! this a lot."
//!
//! **The relation.** `v2` is *strictly looser* than `v1` when re-pinning
//! cannot invalidate any state a packet might currently be in, and
//! cannot retroactively demand evidence a packet has already moved past.
//! Loosening is the common shape of a protocol edit — widening who may
//! claim a step, dropping a sign-off, lowering an assurance bar — and
//! every one of those is safe by construction: nothing a packet has
//! already done stops being enough.
//!
//! **This answers a question about SHAPE, not about any one packet.**
//! If v2 is looser than v1, EVERY in-flight v1 packet converts, whatever
//! state it is in — that is what makes the check worth running once per
//! version pair instead of once per packet. When the verdict is
//! `NeedsReview`, some packets may still convert (a stricter step the
//! packet already completed cannot hurt it), but deciding that needs the
//! packet, and this function deliberately does not look at one.
//!
//! **Conservative on purpose.** Every reason this reports is a case
//! where a packet COULD be invalidated, not one where it necessarily is.
//! `NeedsReview` means "a human or a packet-aware pass decides", never
//! "impossible". The failure we cannot afford is the opposite one:
//! silently re-pinning a packet onto a protocol that demands something
//! it never collected, which turns a completed step into a lie about
//! evidence that was never produced.

use crate::registry::{StepSpec, WorkflowSpec};
use boss_core::job::{Assurance, StepStatus};
use boss_expr::{BinaryOp, Expr};
use std::collections::{BTreeMap, BTreeSet};

/// Why a version pair is not automatically convertible. Each names the
/// step it concerns (or `None` for a workflow-level reason) so an
/// operator reading the verdict knows where to look.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Obstacle {
    /// Step slug (`StepSpec::title`), or `None` for workflow-level.
    pub step: Option<String>,
    /// What got stricter, in words.
    pub reason: String,
    /// WHEN this obstacle actually bites a real packet. `convertibility`
    /// answers for every packet at once and must assume the worst, so it
    /// reports all of them; `convertibility_for_packet` uses this to ask
    /// whether THIS packet, at ITS position, is actually affected.
    pub bites: Bites,
    /// The required field a "required field added" obstacle names, so a
    /// completed row that already collected it can answer it
    /// ([`StoredPacket::collected`], 3b0e241a). `None` for every other.
    pub field: Option<String>,
}

/// When an obstacle bites, given where a packet actually stands.
///
/// The two questions this splits are the ones that make "back compat"
/// feel dragon-infested when they are conflated (bfc74b3a):
/// THE PAST — does the new version retroactively demand evidence this
/// packet never collected? Only a step already COMPLETED can be a lie.
/// THE FUTURE — can the engine still walk what is left? Only a step
/// NOT yet taken can change under the packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bites {
    /// Retroactive evidence. A completed step would be claiming work
    /// that was never done; a step still ahead simply collects it —
    /// true BECAUSE the re-pin re-projects that step's row
    /// ([`crate::repin`]): completion validates the ROW's `fields`, not
    /// the spec's, so a required field the row never received would
    /// never be asked for (backlog 1e973965, until 4347a1af carried it).
    IfDone,
    /// Only affects work the packet has not reached yet.
    IfNotDone,
    /// An inserted step. It bites only if the packet has already moved
    /// BEYOND that position, where the new step would sit behind the
    /// packet and never become workable. Appending a terminal to a
    /// protocol is the common harmless case.
    IfPacketPast,
    /// A changed `ready_when`. It bites a step that has LEFT pending —
    /// ready, active or completed — because the predicate that opened
    /// it is the old one, and nothing re-judges a step once it opened.
    /// A step still pending has never been ready, and a skipped one was
    /// skipped by the readiness engine alone (no actor, no evidence):
    /// the re-pin re-derives both under the target ([`crate::repin`]),
    /// so the target's predicate is simply the one they are walked by
    /// (backlog 4c6b4b74). A step the packet does not carry bites.
    IfPastPending,
    /// Removing trailing readiness conjuncts preserves the opening
    /// predicate of an ordinary ready or active step. A completed row
    /// retains its admission judgment, and a missing row needs review.
    IfCompletedOrMissing,
    /// Structural: the packet cannot be walked either way.
    Always,
}

impl Obstacle {
    fn workflow(reason: impl Into<String>) -> Self {
        Self {
            step: None,
            reason: reason.into(),
            bites: Bites::Always,
            field: None,
        }
    }
    /// Structural — bites wherever the packet stands.
    fn step(slug: &str, reason: impl Into<String>) -> Self {
        Self {
            step: Some(slug.to_string()),
            reason: reason.into(),
            bites: Bites::Always,
            field: None,
        }
    }
    /// Retroactive evidence: harmless until the step is completed.
    fn step_if_done(slug: &str, reason: impl Into<String>) -> Self {
        Self {
            bites: Bites::IfDone,
            ..Self::step(slug, reason)
        }
    }
    /// Changes work the packet has not reached; a step already done is
    /// past caring.
    fn step_if_pending(slug: &str, reason: impl Into<String>) -> Self {
        Self {
            bites: Bites::IfNotDone,
            ..Self::step(slug, reason)
        }
    }
    /// An inserted step: harmless unless the packet is already past it.
    fn step_past(slug: &str, reason: impl Into<String>) -> Self {
        Self {
            bites: Bites::IfPacketPast,
            ..Self::step(slug, reason)
        }
    }
}

/// The verdict for a version pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Convertibility {
    /// `to` is strictly looser than (or identical to) `from`. Every
    /// in-flight packet on `from` can be re-pinned to `to` without
    /// inspecting it.
    Automatic,
    /// Something got stricter, or changed in a way this check cannot
    /// prove safe. Not a refusal — a referral.
    NeedsReview(Vec<Obstacle>),
}

impl Convertibility {
    pub fn is_automatic(&self) -> bool {
        matches!(self, Self::Automatic)
    }
    /// The obstacles, empty when automatic.
    pub fn obstacles(&self) -> &[Obstacle] {
        match self {
            Self::Automatic => &[],
            Self::NeedsReview(o) => o,
        }
    }
}

/// How hard a stamp is to produce. Raising this bar is stricter;
/// lowering it is looser. `None` means the spec did not say, which the
/// runtime reads as the default (`Session`, the weakest) — so an
/// unstated bar and an explicit `Session` are the same requirement and
/// must compare equal, or every protocol that merely *writes down* its
/// existing default would read as a tightening.
fn assurance_rank(a: Option<Assurance>) -> u8 {
    match a.unwrap_or_default() {
        Assurance::Session => 0,
        Assurance::Presence => 1,
    }
}

/// Fields a step REQUIRES at completion. Optional fields are ignored:
/// adding one asks nothing of a packet.
fn required_fields(s: &StepSpec) -> BTreeSet<&str> {
    s.fields
        .iter()
        .filter(|f| f.required)
        .map(|f| f.name.as_str())
        .collect()
}

/// Is `to` strictly looser than `from` — can every in-flight packet on
/// `from` be re-pinned to `to` without being inspected?
///
/// Steps are matched by `title`, which is the stable slug within a
/// workflow (the same identifier `ready_when` predicates reference).
/// Can THIS packet be re-pinned, given where it actually stands?
///
/// THE REFRAME (bfc74b3a). [`convertibility`] answers for a version
/// PAIR — every in-flight packet at once — so it must assume the worst
/// about all of them: any step might be completed, any might not.
/// A real packet has a position, and most obstacles only bite one side
/// of it. A newly required field is a lie only on a step already
/// COMPLETED; an authority change only matters for a step still ahead;
/// an inserted step only strands a packet that has already moved past
/// it. Deciding per step-state rather than per version pair is what
/// makes conversion routine instead of dragon-infested.
///
/// `at` holds the status of each step on this packet, by slug. It used
/// to be only the completed slugs, which could not tell a step that has
/// never been ready from one that is (backlog 4c6b4b74). Structural
/// obstacles and workflow-level ones bite regardless — this filters, it
/// never overrides.
///
/// It judges the MOVE, and the verdict leans on what the move writes:
/// "a step still ahead simply collects it" and "an inserted step ahead
/// of the packet will simply be walked" are true only because the
/// re-pin door re-projects every unfinished step's row and materialises
/// every inserted one ([`crate::repin::plan`], design 7cf202a9 Q2). A
/// door that moved only the pinned version would make both false —
/// which the first door did, measured on page-audit c0d2caf0 (1e973965).
/// The same holds for a changed `ready_when` on a pending or skipped
/// step ([`Bites::IfPastPending`]): it is true only because the re-pin
/// re-derives those steps' readiness under the target.
pub fn convertibility_for_packet(
    from: &WorkflowSpec,
    to: &WorkflowSpec,
    at: &BTreeMap<String, StepStatus>,
) -> Convertibility {
    convertibility_for_stored_packet(from, to, at, &StoredPacket::default())
}

/// What the packet's own rows prove, beyond each step's status. Read at
/// the call site off the stored rows, so this module stays a judgment
/// over data and never reads a database (3b0e241a). The default proves
/// nothing, and then the verdict is exactly [`convertibility_for_packet`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoredPacket {
    /// Steps whose TARGET `ready_when` holds on the packet as stored —
    /// the engine's own pairing, context and evaluation
    /// ([`crate::registry::read_step`]), with the target spec.
    pub target_holds: BTreeSet<String>,
    /// For each step, the target's required fields its row already
    /// satisfies, judged by the completion validator itself
    /// ([`crate::step_registry::StepRegistry::validate_authored_fields`]).
    pub collected: BTreeMap<String, BTreeSet<String>>,
}

/// [`convertibility_for_packet`], with what the packet's rows prove.
///
/// David, 2026-11-26 (backlog 3b0e241a): 86 of 87 open backlog items
/// were refused a move to v22, each for a change this check could not
/// prove harmless though the packet's record proved it. Two judgments
/// read that record, and nothing else here does:
///
/// A CHANGED PREDICATE ON A STEP THAT HAS OPENED ([`Bites::IfPastPending`],
/// [`Bites::IfCompletedOrMissing`]) bites because the predicate that
/// opened it is the old one. When the target's own predicate holds on
/// the packet as stored, the target would open that step too, so it
/// stands where it is. That reading is of the packet BEFORE the move, so
/// it counts only when every step the target predicate reads is
/// COMPLETED: the move leaves a completed row exactly as it ran, while
/// it re-projects an unfinished one and creates an inserted one, either
/// of which could change what the predicate reads.
///
/// A NEW REQUIRED FIELD ON A COMPLETED STEP is retroactive evidence only
/// when the row never collected it. Measured on the nine design-reviews
/// refused for `answer`: every one already holds an `answer`, because
/// the kind they completed under required it.
///
/// Every other obstacle — a changed completion contract, a kind change,
/// sign-offs, assurance, terminals, structure, authority — is judged as
/// before: the record answers neither of those questions.
pub fn convertibility_for_stored_packet(
    from: &WorkflowSpec,
    to: &WorkflowSpec,
    at: &BTreeMap<String, StepStatus>,
    stored: &StoredPacket,
) -> Convertibility {
    let done: BTreeSet<&str> = at
        .iter()
        .filter(|(_, s)| **s == StepStatus::Completed)
        .map(|(slug, _)| slug.as_str())
        .collect();
    // Position in `to`, so an inserted step can be compared against how
    // far the packet has actually walked.
    let order: BTreeMap<&str, usize> = to
        .steps
        .iter()
        .enumerate()
        .map(|(i, s)| (s.title.as_str(), i))
        .collect();
    let past = |slug: &str| -> bool {
        let Some(&pos) = order.get(slug) else {
            return true; // cannot place it — do not claim it is harmless
        };
        done.iter().any(|d| order.get(d).is_some_and(|&i| i > pos))
    };
    // A step the packet does not carry cannot be placed, so it is not
    // claimed harmless.
    let past_pending = |slug: &str| -> bool {
        !matches!(
            at.get(slug),
            Some(StepStatus::Pending) | Some(StepStatus::Skipped)
        )
    };

    // The target opens this step on the packet as stored, reading only
    // completed rows, which the move does not touch. This check uses the
    // current packet state independently of when each input completed
    // relative to the step opening.
    let target_agrees = |slug: &str| -> bool {
        at.contains_key(slug)
            && stored.target_holds.contains(slug)
            && to
                .steps
                .iter()
                .find(|s| s.title == slug)
                .and_then(|s| boss_expr::parse(&s.ready_when).ok())
                .is_some_and(|expr| {
                    boss_expr::references(&expr)
                        .iter()
                        .filter(|path| path.first().is_some_and(|p| p == "steps"))
                        .all(|path| {
                            path.get(1)
                                .is_some_and(|read| at.get(read) == Some(&StepStatus::Completed))
                        })
                })
    };
    let collected = |slug: &str, field: &str| -> bool {
        stored
            .collected
            .get(slug)
            .is_some_and(|fields| fields.contains(field))
    };

    let biting: Vec<Obstacle> = convertibility(from, to)
        .obstacles()
        .iter()
        .filter(|o| match (&o.step, o.bites) {
            // Workflow-level, and anything structural, always bites.
            (None, _) | (_, Bites::Always) => true,
            (Some(slug), Bites::IfDone) => {
                done.contains(slug.as_str())
                    && !o.field.as_deref().is_some_and(|f| collected(slug, f))
            }
            (Some(slug), Bites::IfNotDone) => !done.contains(slug.as_str()),
            (Some(slug), Bites::IfPacketPast) => past(slug),
            (Some(slug), Bites::IfPastPending) => past_pending(slug) && !target_agrees(slug),
            (Some(slug), Bites::IfCompletedOrMissing) => match at.get(slug) {
                None => true,
                Some(StepStatus::Completed) => !target_agrees(slug),
                Some(_) => false,
            },
        })
        .cloned()
        .collect();

    if biting.is_empty() {
        Convertibility::Automatic
    } else {
        Convertibility::NeedsReview(biting)
    }
}

pub fn convertibility(from: &WorkflowSpec, to: &WorkflowSpec) -> Convertibility {
    let mut obstacles = Vec::new();

    if from.kind != to.kind {
        obstacles.push(Obstacle::workflow(format!(
            "different protocols entirely: {} vs {} — conversion is a \
             re-admission, not a re-pin",
            from.kind, to.kind
        )));
        // Nothing below this is meaningful across two different
        // protocols; step slugs that happen to collide would produce
        // noise, not information.
        return Convertibility::NeedsReview(obstacles);
    }

    // A packet's subject was validated at admission against `from`.
    // Narrowing the set can strand a packet whose subject kind is no
    // longer admissible.
    let from_subjects: BTreeSet<&str> = from.subject_kinds.iter().map(String::as_str).collect();
    let to_subjects: BTreeSet<&str> = to.subject_kinds.iter().map(String::as_str).collect();
    for dropped in from_subjects.difference(&to_subjects) {
        obstacles.push(Obstacle::workflow(format!(
            "subject kind `{dropped}` is no longer admissible — a packet \
             about one has nowhere to land"
        )));
    }

    // A field the packet's protocol binds once — `immutable_fields` or
    // `guarded_fields` in its `metadata_schema` — is judged against the
    // PINNED version on every write (`metadata_immutability`). A target
    // that no longer declares it would make the binding writable by the
    // next ordinary PUT or PATCH, so the move would undo the protection
    // rather than carry it: a delayed admission's `envelope` is the case
    // that asked (backlog 84a010cb, design f1d66249). Structural, so it
    // bites wherever the packet stands.
    for declaration in ["immutable_fields", "guarded_fields"] {
        let declared = |spec: &WorkflowSpec| -> BTreeSet<String> {
            spec.metadata_schema
                .get(declaration)
                .and_then(serde_json::Value::as_array)
                .map(|fields| {
                    fields
                        .iter()
                        .filter_map(|f| f.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default()
        };
        let kept = declared(to);
        for dropped in declared(from).difference(&kept) {
            obstacles.push(Obstacle::workflow(format!(
                "`{dropped}` is no longer in metadata_schema.{declaration} — a pinned \
                 packet's binding would become writable by any later write"
            )));
        }
    }

    let from_steps: BTreeMap<&str, &StepSpec> =
        from.steps.iter().map(|s| (s.title.as_str(), s)).collect();
    let to_steps: BTreeMap<&str, &StepSpec> =
        to.steps.iter().map(|s| (s.title.as_str(), s)).collect();

    // A step that exists on a materialized packet but not in the new
    // protocol is orphaned: it has a status, possibly evidence, and
    // nothing to validate it against.
    for slug in from_steps.keys() {
        if !to_steps.contains_key(slug) {
            obstacles.push(Obstacle::step(
                slug,
                "step removed — a materialized step would be orphaned, \
                 with evidence no protocol describes",
            ));
        }
    }

    // A new step is work the packet has not done. Harmless for a packet
    // that has not passed it, fatal for one that is already at a
    // terminal — and which of those is true depends on the packet.
    for slug in to_steps.keys() {
        if !from_steps.contains_key(slug) {
            obstacles.push(Obstacle::step_past(
                slug,
                "step added — packets past this point in the flow would \
                 gain work they have already moved beyond",
            ));
        }
    }

    // ORDER IS PART OF THE CONTRACT, because the runtime does not match
    // steps the way this function does.
    //
    // Everything above compares steps BY TITLE, through a BTreeMap. The
    // engine pairs them POSITIONALLY: step predicates are not stored on
    // the step row (there is no `ready_when` column), so readiness is
    // recomputed by zipping the spec's steps against the job's steps in
    // order (http/steps.rs, `A JOB'S STEP SET IS FIXED AT ADMISSION`).
    //
    // So a version that merely REORDERS the same steps is invisible to
    // every check above — same titles, same specs, same sets — and this
    // function would call it Automatic. Re-pinning on that verdict
    // misaligns every pair, and `registry::reevaluate` then refuses to
    // advance anything: the packet freezes with its terminal pending,
    // never closes, and never leaves its owner's queue.
    //
    // That is not hypothetical, and it is why this compares sequences
    // rather than sets. Design review 32a4e70d gained a step on
    // 2026-08-13 and froze exactly this way, producing feedback
    // 55c92985 — "I finished the top design review and it still shows
    // the same metadata and is in the same queue." A conversion path
    // acting on a wrong Automatic would do that to every in-flight
    // packet at once, and the divergence is only logged at warn.
    //
    // Compares the RELATIVE order of steps present in both specs, so it
    // stays meaningful when steps were also added or removed (each of
    // which is reported above on its own terms).
    let from_common: Vec<&str> = from
        .steps
        .iter()
        .map(|s| s.title.as_str())
        .filter(|t| to_steps.contains_key(t))
        .collect();
    let to_common: Vec<&str> = to
        .steps
        .iter()
        .map(|s| s.title.as_str())
        .filter(|t| from_steps.contains_key(t))
        .collect();
    if from_common != to_common {
        obstacles.push(Obstacle::workflow(format!(
            "steps reordered ({} -> {}) — readiness is recomputed by pairing \
             spec steps to job steps POSITIONALLY, so re-pinning would \
             misalign every pair and freeze the packet",
            from_common.join(", "),
            to_common.join(", ")
        )));
    }

    for (slug, f) in &from_steps {
        let Some(t) = to_steps.get(slug) else {
            continue;
        };

        // A new typed judgment cannot become evidence of work already done.
        // Unfinished rows acquire the target declaration through the repin.
        let before = f.metadata_defaults.get("completion_contract");
        let after = t.metadata_defaults.get("completion_contract");
        if after.is_some() && before != after {
            obstacles.push(Obstacle::step_if_done(
                slug,
                "completion evidence contract added or changed — completed work did not run under that judgment",
            ));
        }

        // A STEP'S KIND CARRIES A COMPLETION CONTRACT THIS FUNCTION
        // CANNOT SEE.
        //
        // `required_fields` below reads `StepSpec.fields` — the fields
        // the WORKFLOW author wrote. That is not the whole contract:
        // the completion validator checks the UNION of those and the
        // field bundle the step's KIND brings from the StepType
        // registry (http/steps.rs, "the union of the kind bundle's
        // fields and the step's own authored fields"). So changing a
        // step's kind can add a required field without touching
        // `fields` at all, and every check here would miss it.
        //
        // THIS ALMOST SHIPPED A WRONG VERDICT. backlog-item v2,
        // published 2026-08-29, changed `design-review` from kind
        // `task` to kind `answer-question` — which requires `verdict`
        // and `answer`. Nothing else about the step moved, so before
        // this check the pair read Automatic. A conversion path acting
        // on it would have re-pinned every in-flight backlog-item onto
        // a protocol demanding two fields they never collected: the
        // exact failure this module's header calls the one we cannot
        // afford.
        //
        // REFERRED, NOT RESOLVED. Deciding what the new kind actually
        // requires means resolving it against the StepType registry,
        // which this function deliberately does not take — it compares
        // two specs and nothing else. Referring costs a human one
        // glance; guessing costs a completed step's honesty. Same
        // reasoning as `ready_when` below, and a kind change is rare
        // enough that the referral is cheap.
        if f.kind != t.kind {
            obstacles.push(Obstacle::step_if_done(
                slug,
                format!(
                    "step kind changed (`{}` -> `{}`) — the kind carries a \
                     field bundle that is part of the completion contract, \
                     and this check does not resolve it against the StepType \
                     registry, so it refers rather than assumes",
                    f.kind, t.kind
                ),
            ));
        }

        if let Some((bites, reason)) = readiness_change_obstacle(f, t) {
            obstacles.push(Obstacle {
                bites,
                ..Obstacle::step(
                    slug,
                    format!(
                        "`ready_when` changed ({} -> {}) — {reason}",
                        f.ready_when, t.ready_when
                    ),
                )
            });
        }

        // Authority. Widening is the loosening we expect most often:
        // `Some(role)` -> `None` opens a step to any authorized actor.
        // Read through `selectors()` so a version that moves a role from
        // the legacy key to `audience = { role = ... }` compares as the
        // no-change it is (f5ebd2e1 car 1).
        let (f_sel, t_sel) = (f.selectors(), t.selectors());
        match (f_sel.authority_role.as_deref(), t_sel.authority_role.as_deref()) {
            (Some(a), Some(b)) if a != b => obstacles.push(Obstacle::step_if_pending(
                slug,
                format!("authority changed `{a}` -> `{b}` — neither contains the other"),
            )),
            (None, Some(b)) => obstacles.push(Obstacle::step(
                slug,
                format!("authority narrowed to `{b}` — a step claimed by someone else is now unclaimable"),
            )),
            // Some -> None is a widening, None -> None and equal roles
            // are no change. All safe.
            _ => {}
        }

        // Sign-offs. Requiring a NEW role means a step already
        // completed under `from` is retroactively missing a stamp.
        let f_signs: BTreeSet<&str> = f.sign_offs_required.iter().map(String::as_str).collect();
        let t_signs: BTreeSet<&str> = t.sign_offs_required.iter().map(String::as_str).collect();
        for added in t_signs.difference(&f_signs) {
            obstacles.push(Obstacle::step_if_done(
                slug,
                format!("sign-off `{added}` added — completed steps would be missing a stamp"),
            ));
        }

        if assurance_rank(t.assurance_required) > assurance_rank(f.assurance_required) {
            obstacles.push(Obstacle::step_if_done(
                slug,
                "assurance raised — stamps already collected were produced \
                 under a weaker bar and cannot be upgraded after the fact",
            ));
        }

        // Required completion fields. Adding one asks for evidence that
        // a completed step never collected.
        for added in required_fields(t).difference(&required_fields(f)) {
            obstacles.push(Obstacle {
                field: Some((*added).to_string()),
                ..Obstacle::step_if_done(
                    slug,
                    format!("required field `{added}` added — completed steps never collected it"),
                )
            });
        }

        // Terminals name the outcome stamped on close. Changing or
        // removing one changes what a closed packet means.
        match (&f.terminal, &t.terminal) {
            (Some(a), Some(b)) if a.outcome != b.outcome => obstacles.push(Obstacle::step_if_done(
                slug,
                format!(
                    "terminal outcome changed `{}` -> `{}` — closed packets \
                     carry the old label",
                    a.outcome, b.outcome
                ),
            )),
            (Some(a), None) => obstacles.push(Obstacle::step_if_done(
                slug,
                format!("terminal `{}` removed — a packet closed here has an outcome the protocol no longer declares", a.outcome),
            )),
            // None -> Some adds a terminal, which strands no existing
            // packet: nothing has closed on a step that was not
            // terminal when they were admitted.
            _ => {}
        }
    }

    if obstacles.is_empty() {
        Convertibility::Automatic
    } else {
        Convertibility::NeedsReview(obstacles)
    }
}

/// Classify only readiness changes. Completion evidence and authority
/// have their own obstacles. The re-pin re-derives pending and skipped
/// rows under the target (4c6b4b74).
fn readiness_change_obstacle(before: &StepSpec, after: &StepSpec) -> Option<(Bites, &'static str)> {
    if before.ready_when == after.ready_when {
        return None;
    }
    if let (Ok(old), Ok(new)) = (
        boss_expr::parse(&before.ready_when),
        boss_expr::parse(&after.ready_when),
    ) {
        // P -> P OR X OR Y evaluates the old tree first (c58d87bd), and
        // A OR B -> A OR X OR B OR Y keeps it too when X cannot fail
        // (3b0e241a).
        if or_widens(&old, &new) {
            return None;
        }
        // P AND X AND Y -> P keeps the exact evaluated prefix
        // (3b0e241a). When the old predicate was true, P was already
        // evaluated successfully as true before any removed term.
        if before.terminal.is_none()
            && after.terminal.is_none()
            && has_left_prefix(&old, &new, BinaryOp::And)
        {
            return Some((
                Bites::IfCompletedOrMissing,
                "removing trailing conjuncts preserves a ready or active row. A \
                 completed or missing row needs review",
            ));
        }
    }
    Some((
        Bites::IfPastPending,
        "this check does not prove one predicate implies the other, so it refers rather than assumes",
    ))
}

/// Does `new` hold on every packet where `old` holds?
///
/// An OR evaluates its arms left to right (`boss_expr::eval`): an arm
/// that fails ends it as an error, an arm that is not a bool is a type
/// error, the first true arm ends it as true, and nesting changes none
/// of that, so both predicates are read as their flat arm sequence.
/// When `old` held, its arms before the deciding one each read false
/// and the deciding one true. `new` proves the same when it carries the
/// old arms, structurally equal and in the same order, and every arm it
/// inserts AHEAD of the last of them cannot fail: such an arm either
/// decides `new` true itself or reads false and hands on to the next.
/// An arm after the last old arm is never reached when `old` held, so
/// it may be anything — the appended case c58d87bd proved.
///
/// backlog-item v21 -> v22 inserted the measure arm BETWEEN the triage
/// and design-review arms of `build`, and 34 packets were referred over
/// it (3b0e241a). A dropped, reordered or fallible arm is still referred.
fn or_widens(old: &Expr, new: &Expr) -> bool {
    let mut owed = or_arms(old).into_iter().peekable();
    for arm in or_arms(new) {
        match owed.peek() {
            None => return true,
            Some(next) if *next == arm => {
                owed.next();
            }
            Some(_) if cannot_fail(arm) => {}
            Some(_) => return false,
        }
    }
    owed.peek().is_none()
}

fn or_arms(expression: &Expr) -> Vec<&Expr> {
    match expression {
        Expr::BinaryOp(BinaryOp::Or, left, right) => {
            let mut arms = or_arms(left);
            arms.extend(or_arms(right));
            arms
        }
        arm => vec![arm],
    }
}

/// An arm that evaluates, on every packet, to a value an OR reads as a
/// bool, without error. Conservative: anything not shown here fails.
///
/// - `steps.<slug>.done` is a JSON bool for every step the packet
///   carries and absent for one it does not (`registry::build_context`
///   writes it; pinned by `a_done_flag_is_a_bool_on_every_packet`), and
///   absent reads false. Any other identifier may hold a string or a
///   number, which an OR refuses.
/// - `=` and `!=` never fail over operands that never fail, and an
///   identifier never fails to resolve: a missing path is absent.
/// - A helper call may fail (no helper is registered for readiness), and
///   an ordering comparison fails across kinds.
fn cannot_fail(expression: &Expr) -> bool {
    match expression {
        Expr::Literal(boss_expr::Value::Bool(_)) => true,
        Expr::Identifier(path) => path.len() == 3 && path[0] == "steps" && path[2] == "done",
        Expr::UnaryOp(boss_expr::UnaryOp::Not, inner) => cannot_fail(inner),
        Expr::BinaryOp(BinaryOp::And | BinaryOp::Or, left, right) => {
            cannot_fail(left) && cannot_fail(right)
        }
        Expr::BinaryOp(BinaryOp::Eq | BinaryOp::Neq, left, right) => {
            resolves(left) && resolves(right)
        }
        _ => false,
    }
}

/// An operand that evaluates to SOME value on every packet.
fn resolves(expression: &Expr) -> bool {
    match expression {
        Expr::Literal(_) | Expr::Identifier(_) => true,
        Expr::List(items) => items.iter().all(resolves),
        other => cannot_fail(other),
    }
}

/// Walk the exact left chain. An insertion, reorder or parse failure
/// cannot be treated as an equivalent evaluation prefix.
fn has_left_prefix(mut expression: &Expr, prefix: &Expr, operator: BinaryOp) -> bool {
    while let Expr::BinaryOp(op, left, _) = expression {
        if *op != operator {
            break;
        }
        if left.as_ref() == prefix {
            return true;
        }
        expression = left;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::Terminal;
    use boss_core::job::StepField;

    fn step(title: &str) -> StepSpec {
        StepSpec {
            title: title.to_string(),
            kind: "task".to_string(),
            ready_when: "true".to_string(),
            terminal: None,
            title_template: String::new(),
            sign_offs_required: Vec::new(),
            assurance_required: None,
            duration_hours: None,
            resources: None,
            labor_hours: None,
            wall_clock_hours: None,
            fields: Vec::new(),
            authority_role: None,
            claimable: None,
            executor: None,
            executor_class: None,
            audience: None,
            agent: None,
            eligibility: Vec::new(),
            metadata_defaults: serde_json::json!({}),
        }
    }

    fn wf(steps: Vec<StepSpec>) -> WorkflowSpec {
        WorkflowSpec::platform_seed(
            "design-doc-review",
            "Design doc review",
            "governance",
            vec!["custom".to_string()],
            steps,
        )
    }

    fn field(name: &str, required: bool) -> StepField {
        StepField {
            required,
            ..StepField::new(name.to_string(), "string".to_string())
        }
    }

    #[test]
    fn a_protocol_is_convertible_to_itself() {
        // Idempotence. Republishing an unchanged protocol must not
        // strand its own packets.
        let a = wf(vec![step("review")]);
        assert_eq!(convertibility(&a, &a), Convertibility::Automatic);
    }

    /// A binding declaration the target drops is a structural obstacle;
    /// one it keeps, or one it adds, is not (backlog 84a010cb).
    #[test]
    fn dropping_a_bound_metadata_declaration_does_not_convert() {
        let declaring = |schema: serde_json::Value| {
            let mut w = wf(vec![step("review")]);
            w.metadata_schema = schema;
            w
        };
        let both = declaring(serde_json::json!({
            "immutable_fields": ["envelope"], "guarded_fields": ["attempt"]
        }));
        let only_immutable = declaring(serde_json::json!({"immutable_fields": ["envelope"]}));
        let v = convertibility(&both, &only_immutable);
        let reasons: Vec<&str> = v.obstacles().iter().map(|o| o.reason.as_str()).collect();
        assert_eq!(reasons.len(), 1, "{reasons:?}");
        assert!(reasons[0].contains("`attempt`") && reasons[0].contains("guarded_fields"));
        assert_eq!(v.obstacles()[0].bites, Bites::Always);
        assert!(convertibility(&both, &both).is_automatic());
        assert!(convertibility(&only_immutable, &both).is_automatic());
    }

    #[test]
    fn widening_authority_converts_automatically() {
        // THE CASE THIS WAS BUILT FOR. Loosening design-doc-review so
        // an agent may perform the review, not only David, is exactly
        // `Some(role)` -> `None` on the review step.
        let mut narrow = step("review");
        narrow.authority_role = Some("cto".to_string());
        let wide = step("review");
        let v = convertibility(&wf(vec![narrow]), &wf(vec![wide]));
        assert!(
            v.is_automatic(),
            "opening a step to more actors cannot invalidate a packet: {:?}",
            v.obstacles()
        );
    }

    /// THE VERDICT THIS FUNCTION ALMOST GAVE ABOUT A REAL PUBLISH.
    ///
    /// backlog-item v2 (2026-08-29) changed `design-review` from kind
    /// `task` to kind `answer-question`, which brings required
    /// `verdict` and `answer` from the StepType bundle. `fields` on the
    /// spec did not move, so every other check saw an identical step
    /// and the pair read Automatic — a conversion acting on it would
    /// have demanded two fields no in-flight packet had collected.
    #[test]
    fn changing_a_steps_kind_needs_review() {
        let before = step("design-review");
        let mut after = step("design-review");
        after.kind = "answer-question".to_string();

        let v = convertibility(&wf(vec![before]), &wf(vec![after]));
        assert!(
            !v.is_automatic(),
            "a kind change can add required fields without touching \
             StepSpec.fields, which is the only place required_fields looks"
        );
        let o = &v.obstacles()[0];
        assert_eq!(o.step.as_deref(), Some("design-review"));
        assert!(
            o.reason.contains("field bundle"),
            "the reason must say WHY a kind change matters, not just that it \
             happened: {:?}",
            o.reason
        );
    }

    /// ...and an unchanged kind must stay silent, or every loosening
    /// would be referred and Automatic would stop meaning anything.
    #[test]
    fn keeping_the_kind_stays_automatic() {
        let mut before = step("review");
        before.kind = "sign-off".to_string();
        let mut after = step("review");
        after.kind = "sign-off".to_string();
        after.authority_role = None;
        assert!(convertibility(&wf(vec![before]), &wf(vec![after])).is_automatic());
    }

    /// THE CASE EVERY OTHER CHECK IS BLIND TO.
    ///
    /// Same titles, same specs, same sets — only the sequence moved.
    /// Every comparison in this function goes through a BTreeMap keyed
    /// by title, so before this check the verdict was Automatic. The
    /// engine pairs spec steps to job steps positionally, so acting on
    /// that verdict would misalign every pair and freeze the packet
    /// with its terminal pending (the 32a4e70d / 55c92985 failure).
    #[test]
    fn reordering_the_same_steps_is_not_automatic() {
        let forward = wf(vec![step("triage"), step("review"), step("closed")]);
        let swapped = wf(vec![step("review"), step("triage"), step("closed")]);

        let v = convertibility(&forward, &swapped);
        assert!(
            !v.is_automatic(),
            "a pure reorder changes which spec step each job step is paired \
             with; nothing else in this function can see it"
        );
        let o = &v.obstacles()[0];
        assert_eq!(o.step, None, "reordering is a workflow-level fact");
        assert!(
            o.reason.contains("reordered") && o.reason.contains("POSITIONALLY"),
            "the reason must name the pairing that breaks: {:?}",
            o.reason
        );
    }

    /// ...and the check must not fire on an unchanged sequence, or every
    /// ordinary loosening would be referred for review and the
    /// Automatic verdict would stop meaning anything.
    #[test]
    fn keeping_the_order_stays_automatic() {
        let before = wf(vec![step("triage"), step("review"), step("closed")]);
        let after = wf(vec![step("triage"), step("review"), step("closed")]);
        assert!(convertibility(&before, &after).is_automatic());
    }

    /// A step added or removed is already reported on its own terms.
    /// The order check compares only the steps present in BOTH specs,
    /// so it stays quiet about a sequence that did not actually move —
    /// otherwise every add/remove would carry a second, misleading
    /// "reordered" obstacle naming steps nobody touched.
    #[test]
    fn inserting_a_step_does_not_also_report_a_phantom_reorder() {
        let before = wf(vec![step("triage"), step("review")]);
        let after = wf(vec![step("triage"), step("measure"), step("review")]);

        let v = convertibility(&before, &after);
        assert!(
            !v.is_automatic(),
            "an added step is work a packet may have passed"
        );
        assert!(
            v.obstacles()
                .iter()
                .all(|o| !o.reason.contains("reordered")),
            "triage and review kept their relative order: {:?}",
            v.obstacles()
        );
    }

    #[test]
    fn narrowing_authority_needs_review() {
        let open = step("review");
        let mut narrow = step("review");
        narrow.authority_role = Some("cto".to_string());
        let v = convertibility(&wf(vec![open]), &wf(vec![narrow]));
        assert!(!v.is_automatic());
        assert_eq!(v.obstacles()[0].step.as_deref(), Some("review"));
    }

    #[test]
    fn dropping_a_sign_off_is_looser_but_adding_one_is_not() {
        let mut with = step("review");
        with.sign_offs_required = vec!["cto".to_string()];
        let without = step("review");

        assert!(
            convertibility(&wf(vec![with.clone()]), &wf(vec![without.clone()])).is_automatic(),
            "dropping a required stamp asks less of every packet"
        );
        let tightened = convertibility(&wf(vec![without]), &wf(vec![with]));
        assert!(!tightened.is_automatic());
        assert!(
            tightened.obstacles()[0].reason.contains("missing a stamp"),
            "the reason must say what breaks: {:?}",
            tightened.obstacles()
        );
    }

    #[test]
    fn adding_a_required_field_needs_review_but_an_optional_one_does_not() {
        let bare = step("review");
        let mut optional = step("review");
        optional.fields = vec![field("note", false)];
        let mut demanded = step("review");
        demanded.fields = vec![field("note", true)];

        assert!(
            convertibility(&wf(vec![bare.clone()]), &wf(vec![optional])).is_automatic(),
            "an optional field asks nothing of a completed step"
        );
        assert!(!convertibility(&wf(vec![bare]), &wf(vec![demanded])).is_automatic());
    }

    #[test]
    fn raising_assurance_needs_review_and_lowering_it_does_not() {
        let mut session = step("review");
        session.assurance_required = Some(Assurance::Session);
        let mut presence = step("review");
        presence.assurance_required = Some(Assurance::Presence);

        assert!(
            !convertibility(&wf(vec![session.clone()]), &wf(vec![presence.clone()])).is_automatic()
        );
        assert!(convertibility(&wf(vec![presence]), &wf(vec![session])).is_automatic());
    }

    #[test]
    fn writing_down_the_default_assurance_is_not_a_tightening() {
        // `None` means "unstated", which the runtime reads as Session.
        // If this compared as weaker-than-Session, every protocol that
        // merely made its existing default explicit would read as a
        // tightening and strand its packets for no reason.
        let unstated = step("review");
        let mut explicit = step("review");
        explicit.assurance_required = Some(Assurance::Session);
        assert!(convertibility(&wf(vec![unstated]), &wf(vec![explicit])).is_automatic());
    }

    #[test]
    fn removing_a_step_orphans_it() {
        let v = convertibility(
            &wf(vec![step("review"), step("flush")]),
            &wf(vec![step("review")]),
        );
        assert!(!v.is_automatic());
        assert_eq!(v.obstacles()[0].step.as_deref(), Some("flush"));
    }

    #[test]
    fn adding_a_step_needs_review() {
        let v = convertibility(
            &wf(vec![step("review")]),
            &wf(vec![step("review"), step("audit")]),
        );
        assert!(!v.is_automatic());
        assert!(v.obstacles()[0].reason.contains("step added"));
    }

    #[test]
    fn editing_a_predicate_is_referred_not_guessed() {
        let mut edited = step("review");
        edited.ready_when = "job.metadata.ready = true".to_string();
        let v = convertibility(&wf(vec![step("review")]), &wf(vec![edited]));
        assert!(!v.is_automatic());
        assert!(
            v.obstacles()[0].reason.contains("does not prove"),
            "the verdict must be honest about WHY it referred: {:?}",
            v.obstacles()
        );
    }

    #[test]
    fn narrowing_the_admissible_subjects_strands_packets() {
        let mut from = wf(vec![step("review")]);
        from.subject_kinds = vec!["custom".to_string(), "asset".to_string()];
        let to = wf(vec![step("review")]);
        let v = convertibility(&from, &to);
        assert!(!v.is_automatic());
        assert!(v.obstacles()[0].reason.contains("asset"));
    }

    #[test]
    fn changing_a_terminal_outcome_needs_review() {
        let mut a = step("done");
        a.terminal = Some(Terminal {
            outcome: "succeeded".to_string(),
        });
        let mut b = step("done");
        b.terminal = Some(Terminal {
            outcome: "shipped".to_string(),
        });
        assert!(!convertibility(&wf(vec![a]), &wf(vec![b])).is_automatic());
    }

    #[test]
    fn two_different_protocols_are_not_a_re_pin() {
        let a = wf(vec![step("review")]);
        let mut b = wf(vec![step("review")]);
        b.kind = "ship-a-change".to_string();
        let v = convertibility(&a, &b);
        assert!(!v.is_automatic());
        assert_eq!(
            v.obstacles().len(),
            1,
            "comparing steps across unrelated protocols would be noise, not information"
        );
    }

    #[test]
    fn several_tightenings_are_all_reported_not_just_the_first() {
        // An operator deciding whether to convert needs the whole list;
        // fixing one obstacle only to be shown the next is the slow
        // version of this tool.
        let bare = step("review");
        let mut tight = step("review");
        tight.authority_role = Some("cto".to_string());
        tight.sign_offs_required = vec!["cfo".to_string()];
        tight.fields = vec![field("evidence", true)];
        let v = convertibility(&wf(vec![bare]), &wf(vec![tight]));
        assert_eq!(v.obstacles().len(), 3, "{:?}", v.obstacles());
    }

    // -----------------------------------------------------------------
    // Per-packet conversion: decide on where the packet stands.
    // -----------------------------------------------------------------

    fn done(slugs: &[&str]) -> BTreeMap<String, StepStatus> {
        slugs
            .iter()
            .map(|s| (s.to_string(), StepStatus::Completed))
            .collect()
    }

    fn standing(steps: &[(&str, StepStatus)]) -> BTreeMap<String, StepStatus> {
        steps.iter().map(|(s, st)| (s.to_string(), *st)).collect()
    }

    /// The v2 -> v14 backlog-item move, reduced (backlog 4c6b4b74):
    /// `build` gains a `measure` arm. On 70da1212 triage routed
    /// `verify`, so `build` was SKIPPED under v2 and `measure` is
    /// active. Nothing opened `build`, so its new predicate asks
    /// nothing of the past — the re-pin re-derives it.
    fn gains_a_measure_arm() -> (WorkflowSpec, WorkflowSpec) {
        let mut measure = step("measure");
        measure.ready_when = "steps.triage.done".to_string();
        let mut build = step("build");
        build.ready_when =
            "steps.triage.done AND steps.triage.metadata.disposition = \"build\"".to_string();
        let before = wf(vec![step("triage"), measure.clone(), build.clone()]);
        build.ready_when = format!(
            "({}) OR (steps.measure.done AND steps.measure.metadata.disposition = \"build\")",
            build.ready_when
        );
        (before, wf(vec![step("triage"), measure, build]))
    }

    #[test]
    fn a_changed_predicate_on_a_step_that_never_opened_is_re_derived_not_referred() {
        let (before, after) = gains_a_measure_arm();
        assert!(
            convertibility(&before, &after).is_automatic(),
            "the exact old predicate remains the first OR branch"
        );
        for build in [StepStatus::Skipped, StepStatus::Pending] {
            let at = standing(&[
                ("triage", StepStatus::Completed),
                ("measure", StepStatus::Active),
                ("build", build),
            ]);
            assert_eq!(
                convertibility_for_packet(&before, &after, &at),
                Convertibility::Automatic,
                "build is {build:?}: no predicate of it ever held, so the target's is the one \
                 it is walked by"
            );
        }
    }

    /// THE CONTROL, and the refusal the packet asked to keep: once a
    /// step has opened, the predicate that opened it is the old one,
    /// and this check still cannot prove the new one agrees.
    #[test]
    fn a_changed_predicate_on_a_step_that_opened_is_still_referred() {
        let (before, mut after) = gains_a_measure_arm();
        after.steps[2].ready_when =
            format!("({}) AND steps.measure.done", before.steps[2].ready_when);
        for build in [StepStatus::Ready, StepStatus::Active, StepStatus::Completed] {
            let at = standing(&[
                ("triage", StepStatus::Completed),
                ("measure", StepStatus::Skipped),
                ("build", build),
            ]);
            let v = convertibility_for_packet(&before, &after, &at);
            assert!(
                v.obstacles()
                    .iter()
                    .any(|o| o.step.as_deref() == Some("build") && o.reason.contains("ready_when")),
                "build is {build:?}: {v:?}"
            );
        }
        assert!(
            !convertibility_for_packet(&before, &after, &standing(&[])).is_automatic(),
            "a step the packet does not carry cannot be placed, so it bites"
        );
    }

    #[test]
    fn an_existing_left_or_branch_preserves_every_opened_step() {
        let (before, after) = gains_a_measure_arm();
        for build in [StepStatus::Ready, StepStatus::Active, StepStatus::Completed] {
            assert_eq!(
                convertibility_for_packet(&before, &after, &standing(&[("build", build)])),
                Convertibility::Automatic,
                "{build:?} retains its exact predicate"
            );
        }
    }

    #[test]
    fn multiple_appended_or_branches_keep_the_old_evaluation_prefix() {
        let mut build = step("build");
        let triage = "(steps.triage.done AND steps.triage.metadata.disposition = \"build\")";
        let review =
            "(steps.design-review.done AND steps.design-review.metadata.verdict = \"approved\")";
        let measure = "(steps.measure.done AND steps.measure.metadata.disposition = \"build\")";
        let draft =
            "(steps.draft-design.done AND steps.draft-design.metadata.disposition = \"recorded\")";
        build.ready_when = format!("{triage} OR {review}");
        let before = wf(vec![build.clone()]);
        build.ready_when = format!("{triage} OR {review} OR {measure} OR {draft}");
        let appended = wf(vec![build.clone()]);
        // backlog-item v21 -> v22, exactly (3b0e241a): the measure arm
        // sits BETWEEN the two original arms.
        build.ready_when = format!("{triage} OR {measure} OR {review} OR {draft}");
        let interleaved = wf(vec![build.clone()]);
        // The same position, an arm that CAN fail: a bare metadata value
        // in boolean position is a type error unless it is a bool.
        build.ready_when = format!("{triage} OR job.metadata.route OR {review} OR {draft}");
        let interleaved_fallible = wf(vec![build]);

        for status in [StepStatus::Ready, StepStatus::Active, StepStatus::Completed] {
            let at = standing(&[("build", status)]);
            assert_eq!(
                convertibility_for_packet(&before, &interleaved, &at),
                Convertibility::Automatic,
                "an interleaved arm that cannot fail only adds a way to be true, for {status:?}"
            );
            assert!(
                !convertibility_for_packet(&before, &interleaved_fallible, &at).is_automatic(),
                "an interleaved arm that can fail can stop the original arm being reached"
            );
            assert_eq!(
                convertibility_for_packet(&before, &appended, &at),
                Convertibility::Automatic,
                "the original prefix runs first for {status:?}"
            );
        }
    }

    #[test]
    fn removing_trailing_conjuncts_preserves_the_left_evaluation_prefix() {
        let mut build = step("build");
        let left = "(steps.triage.done OR steps.design-review.done)";
        let route = "job.metadata.route = \"build\"";
        build.ready_when = format!("{left} AND {route} AND steps.measure.done");
        let before = wf(vec![build.clone()]);

        for predicate in [left.to_string(), format!("({left} AND {route})")] {
            build.ready_when = predicate;
            let after = wf(vec![build.clone()]);
            for status in [StepStatus::Ready, StepStatus::Active] {
                assert_eq!(
                    convertibility_for_packet(&before, &after, &standing(&[("build", status)])),
                    Convertibility::Automatic,
                    "{} retains an exact left AND prefix for {status:?}",
                    build.ready_when
                );
            }
        }

        for predicate in [
            format!("{left} AND steps.measure.done"),
            format!("{route} AND {left}"),
            format!("{left} AND"),
        ] {
            build.ready_when = predicate;
            let after = wf(vec![build.clone()]);
            let verdict = convertibility_for_packet(
                &before,
                &after,
                &standing(&[("build", StepStatus::Active)]),
            );
            assert!(
                verdict.obstacles().iter().any(|obstacle| {
                    obstacle.step.as_deref() == Some("build")
                        && obstacle.reason.contains("ready_when")
                }),
                "{} does not keep the evaluation prefix: {verdict:?}",
                build.ready_when
            );
        }
    }

    #[test]
    fn removing_trailing_conjuncts_keeps_independent_conversion_obstacles() {
        let mut build = step("build");
        build.ready_when = "steps.triage.done AND steps.measure.done".into();
        let mut before = wf(vec![build.clone()]);
        build.ready_when = "steps.triage.done".into();
        let mut after = wf(vec![build]);
        for at in [standing(&[]), standing(&[("build", StepStatus::Completed)])] {
            let verdict = convertibility_for_packet(&before, &after, &at);
            assert!(
                verdict
                    .obstacles()
                    .iter()
                    .any(|o| o.reason.contains("ready_when")),
                "{verdict:?}"
            );
        }

        let active = standing(&[("build", StepStatus::Active)]);
        after.steps[0].authority_role = Some("reviewer".into());
        let verdict = convertibility_for_packet(&before, &after, &active);
        assert!(
            verdict
                .obstacles()
                .iter()
                .any(|o| o.reason.contains("authority narrowed")),
            "{verdict:?}"
        );
        after.steps[0].authority_role = None;

        let terminal = Terminal {
            outcome: "closed".into(),
        };
        before.steps[0].terminal = Some(terminal.clone());
        after.steps[0].terminal = Some(terminal);
        let verdict = convertibility_for_packet(&before, &after, &active);
        assert!(
            verdict
                .obstacles()
                .iter()
                .any(|o| o.reason.contains("ready_when")),
            "{verdict:?}"
        );
    }

    #[test]
    fn predicate_widening_parses_the_exact_left_branch_and_refuses_other_changes() {
        let mut original = step("build");
        original.ready_when = "steps.triage.done AND job.metadata.route = \"build\"".into();
        let before = wf(vec![original.clone()]);
        for predicate in [
            "((steps.triage.done AND job.metadata.route = \"build\")) OR steps.measure.done",
            "( steps.triage.done  AND  job.metadata.route = \"build\" ) OR unknown_helper()",
            // A done flag is always a bool or absent, so an arm before
            // the original cannot stop it being reached (3b0e241a).
            "steps.measure.done OR (steps.triage.done AND job.metadata.route = \"build\")",
            "NOT (job.metadata.lane = [\"a\", job.metadata.b]) OR (steps.triage.done AND job.metadata.route = \"build\")",
        ] {
            let mut widened = original.clone();
            widened.ready_when = predicate.into();
            assert!(
                convertibility(&before, &wf(vec![widened])).is_automatic(),
                "{predicate}"
            );
        }
        for predicate in [
            // Each prepended arm CAN fail on some packet, so it can stop
            // the original arm being reached: referred.
            "job.metadata.flag OR (steps.triage.done AND job.metadata.route = \"build\")",
            "steps.measure.metadata.done OR (steps.triage.done AND job.metadata.route = \"build\")",
            "job.metadata.n > 2 OR (steps.triage.done AND job.metadata.route = \"build\")",
            "unknown_helper() = true OR (steps.triage.done AND job.metadata.route = \"build\")",
            "(steps.triage.done AND job.metadata.route = \"build\") AND steps.measure.done",
            "(steps.triage.done AND job.metadata.route = \"design\") OR steps.measure.done",
            "(steps.other.done AND job.metadata.route = \"build\") OR steps.measure.done",
            "job.metadata.route = \"P OR X\"",
            "(steps.triage.done AND job.metadata.route = \"build\") OR",
        ] {
            let mut changed = original.clone();
            changed.ready_when = predicate.into();
            assert!(
                !convertibility(&before, &wf(vec![changed])).is_automatic(),
                "{predicate}"
            );
        }
        original.ready_when = "steps.triage.done AND".into();
        let mut changed = original.clone();
        changed.ready_when = format!("({}) OR true", original.ready_when);
        assert!(!convertibility(&wf(vec![original]), &wf(vec![changed])).is_automatic());
    }

    #[test]
    fn widening_keeps_the_evaluators_short_circuit_and_helper_errors() {
        let payload = serde_json::json!({"old": true});
        let context = boss_expr::Context {
            payload: &payload,
            helpers: &boss_expr::NoHelpers,
        };
        let preserved = boss_expr::parse("old OR unknown_helper()").expect("valid OR");
        assert_eq!(
            boss_expr::eval(&preserved, &context),
            Ok(boss_expr::Value::Bool(true))
        );
        let reordered = boss_expr::parse("unknown_helper() OR old").expect("valid reordered OR");
        assert!(matches!(
            boss_expr::eval(&reordered, &context),
            Err(boss_expr::EvalError::UnknownHelper(_))
        ));
        let mut old = step("build");
        old.ready_when = "old".into();
        let before = wf(vec![old.clone()]);
        old.ready_when = "unknown_helper() OR old".into();
        assert!(!convertibility(&before, &wf(vec![old])).is_automatic());
    }

    #[test]
    fn predicate_widening_does_not_remove_independent_evidence_or_authority_obstacles() {
        let (before, mut after) = gains_a_measure_arm();
        after.steps[2].fields.push(field("receipt", true));
        let verdict = convertibility_for_packet(
            &before,
            &after,
            &standing(&[("build", StepStatus::Completed)]),
        );
        assert!(
            !verdict.is_automatic(),
            "retroactive evidence still refuses"
        );
        assert!(
            verdict
                .obstacles()
                .iter()
                .all(|o| !o.reason.contains("ready_when"))
        );
        let (before, mut after) = gains_a_measure_arm();
        after.steps[2].authority_role = Some("platform-admin".into());
        assert!(
            !convertibility_for_packet(
                &before,
                &after,
                &standing(&[("build", StepStatus::Active)])
            )
            .is_automatic()
        );
    }

    /// THE CASE THIS WAS BUILT FOR. ship-a-change v31 appends a third
    /// terminal (`settled`) so operational work stops closing as an
    /// abort. Appending is invisible to every packet that has not
    /// reached the end — but the PAIR check must still refuse, because
    /// it speaks for packets that HAVE.
    #[test]
    fn appending_a_terminal_converts_a_packet_that_has_not_finished() {
        let before = wf(vec![step("scope"), step("build"), step("merged")]);
        let after = wf(vec![
            step("scope"),
            step("build"),
            step("merged"),
            step("settled"),
        ]);
        assert!(
            !convertibility(&before, &after).is_automatic(),
            "the version pair must stay cautious — it speaks for every packet"
        );
        assert_eq!(
            convertibility_for_packet(&before, &after, &done(&["scope", "build"])),
            Convertibility::Automatic,
            "a packet standing at build is not affected by a terminal appended after it"
        );
    }

    /// ...and the same append DOES bite a packet that already walked
    /// past the insertion point, which is what the obstacle warns about.
    #[test]
    fn an_inserted_step_bites_a_packet_already_past_it() {
        let before = wf(vec![step("scope"), step("build"), step("merged")]);
        let after = wf(vec![
            step("scope"),
            step("inspection"),
            step("build"),
            step("merged"),
        ]);
        assert!(
            !convertibility_for_packet(&before, &after, &done(&["scope", "build"])).is_automatic(),
            "a step inserted behind a packet would never become workable"
        );
    }

    /// RETROACTIVE EVIDENCE IS ABOUT THE PAST ONLY. A newly required
    /// field is a lie on a step already completed, and simply the
    /// contract on a step still ahead.
    #[test]
    fn a_new_required_field_bites_only_a_step_already_completed() {
        let before = wf(vec![step("scope"), step("build")]);
        let mut tighter = step("build");
        tighter.fields = vec![field("test", true)];
        let after = wf(vec![step("scope"), tighter]);

        assert!(!convertibility(&before, &after).is_automatic());
        assert_eq!(
            convertibility_for_packet(&before, &after, &done(&["scope"])),
            Convertibility::Automatic,
            "build is still ahead — the field will simply be collected"
        );
        assert!(
            !convertibility_for_packet(&before, &after, &done(&["scope", "build"])).is_automatic(),
            "build is done — claiming it collected a field it never did is the lie"
        );
    }

    /// STRUCTURE IS NOT NEGOTIABLE BY POSITION. A removed step orphans a
    /// materialized step wherever the packet stands, so no step-state
    /// makes it automatic. This is the guard against the filter
    /// becoming a way to wave things through.
    #[test]
    fn a_removed_step_is_never_convertible_whatever_the_position() {
        let before = wf(vec![step("scope"), step("build")]);
        let after = wf(vec![step("scope")]);
        for at in [&done(&[]), &done(&["scope"]), &done(&["scope", "build"])] {
            assert!(
                !convertibility_for_packet(&before, &after, at).is_automatic(),
                "removal must bite at every position"
            );
        }
    }

    // -----------------------------------------------------------------
    // The packet as stored: what its record proves (3b0e241a).
    // -----------------------------------------------------------------

    /// An arm is matched only in order, and a dropped or reordered
    /// original arm is never proven, whatever the inserted arms are.
    #[test]
    fn an_original_arm_dropped_or_moved_is_still_referred() {
        let mut build = step("build");
        build.ready_when = "steps.a.done OR steps.b.done".into();
        let before = wf(vec![build.clone()]);
        for predicate in [
            "steps.a.done OR steps.m.done",
            "steps.b.done OR steps.a.done",
            "steps.a.done",
        ] {
            build.ready_when = predicate.into();
            assert!(
                !convertibility(&before, &wf(vec![build.clone()])).is_automatic(),
                "{predicate}"
            );
        }
    }

    /// backlog-item v16 -> v22's `design-review`, reduced: the target
    /// adds a conjunct, which no structural check can prove implied.
    fn design_review_gains_a_conjunct() -> (WorkflowSpec, WorkflowSpec) {
        let draft = step("draft-design");
        let mut review = step("design-review");
        review.ready_when = "steps.draft-design.done AND NOT \
             (steps.draft-design.metadata.disposition = \"duplicate\")"
            .into();
        let before = wf(vec![draft.clone(), review.clone()]);
        review.ready_when = format!(
            "{} AND NOT (steps.draft-design.metadata.disposition = \"recorded\")",
            review.ready_when
        );
        (before, wf(vec![draft, review]))
    }

    fn target_holds(slugs: &[&str]) -> StoredPacket {
        StoredPacket {
            target_holds: slugs.iter().map(|s| s.to_string()).collect(),
            ..StoredPacket::default()
        }
    }

    #[test]
    fn a_narrowed_predicate_the_target_holds_on_the_packet_as_stored_is_not_referred() {
        let (before, after) = design_review_gains_a_conjunct();
        for review in [StepStatus::Ready, StepStatus::Active, StepStatus::Completed] {
            let at = standing(&[
                ("draft-design", StepStatus::Completed),
                ("design-review", review),
            ]);
            assert!(
                !convertibility_for_packet(&before, &after, &at).is_automatic(),
                "{review:?}: the pair alone cannot prove a narrowing"
            );
            assert_eq!(
                convertibility_for_stored_packet(
                    &before,
                    &after,
                    &at,
                    &target_holds(&["design-review"])
                ),
                Convertibility::Automatic,
                "{review:?}: the target's own predicate holds on this packet"
            );
            let refused = convertibility_for_stored_packet(
                &before,
                &after,
                &at,
                &target_holds(&["draft-design"]),
            );
            assert!(
                refused.obstacles().iter().any(|o| {
                    o.step.as_deref() == Some("design-review") && o.reason.contains("ready_when")
                }),
                "{review:?}: a narrowing the target does not hold is still referred: {refused:?}"
            );
        }
    }

    /// The reading is of the packet BEFORE the move. It stands only when
    /// every step the target reads is completed, which the move leaves
    /// as it ran; an unfinished row is re-projected, an inserted one is
    /// created, so what the target reads there can still change.
    #[test]
    fn a_target_that_reads_an_unfinished_or_missing_step_is_still_referred() {
        let (before, after) = design_review_gains_a_conjunct();
        for draft in [
            StepStatus::Pending,
            StepStatus::Ready,
            StepStatus::Active,
            StepStatus::Skipped,
        ] {
            let at = standing(&[
                ("draft-design", draft),
                ("design-review", StepStatus::Active),
            ]);
            assert!(
                !convertibility_for_stored_packet(
                    &before,
                    &after,
                    &at,
                    &target_holds(&["design-review"])
                )
                .is_automatic(),
                "draft-design is {draft:?}"
            );
        }
        let at = standing(&[("design-review", StepStatus::Completed)]);
        assert!(
            !convertibility_for_stored_packet(
                &before,
                &after,
                &at,
                &target_holds(&["design-review"])
            )
            .is_automatic(),
            "a step the packet does not carry"
        );
    }

    /// RETROACTIVE EVIDENCE, read off the record: a newly required field
    /// is a lie on a completed step only when the row never collected it.
    #[test]
    fn a_required_field_the_completed_row_already_collected_is_not_retroactive() {
        let before = wf(vec![step("scope"), step("design-review")]);
        let mut tighter = step("design-review");
        tighter.fields = vec![field("answer", true)];
        let after = wf(vec![step("scope"), tighter]);
        let at = done(&["scope", "design-review"]);
        let collected = |slug: &str, name: &str| StoredPacket {
            collected: BTreeMap::from([(slug.to_string(), BTreeSet::from([name.to_string()]))]),
            ..StoredPacket::default()
        };
        assert_eq!(
            convertibility_for_stored_packet(
                &before,
                &after,
                &at,
                &collected("design-review", "answer")
            ),
            Convertibility::Automatic,
            "the completed row holds the field the target requires"
        );
        for stored in [
            StoredPacket::default(),
            collected("design-review", "verdict"),
            collected("scope", "answer"),
        ] {
            assert!(
                !convertibility_for_stored_packet(&before, &after, &at, &stored).is_automatic(),
                "{stored:?}"
            );
        }
    }

    /// The record clears only the two judgments it can answer. A changed
    /// completion contract, a kind change, a removed step and an
    /// authority narrowing stand whatever the packet holds.
    #[test]
    fn the_packet_record_never_clears_a_contract_kind_structural_or_authority_obstacle() {
        let everything = StoredPacket {
            target_holds: ["build", "scope"].iter().map(|s| s.to_string()).collect(),
            collected: BTreeMap::from([(
                "build".to_string(),
                ["answer", "completion_contract"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
            )]),
        };
        let before = wf(vec![step("scope"), step("build")]);
        let at = done(&["scope", "build"]);

        let mut contract = step("build");
        contract.metadata_defaults = serde_json::json!({"completion_contract": "c-v1"});
        let mut kind = step("build");
        kind.kind = "answer-question".into();
        let mut narrowed = step("build");
        narrowed.authority_role = Some("cto".into());
        for after in [
            wf(vec![step("scope"), contract]),
            wf(vec![step("scope"), kind]),
            wf(vec![step("scope"), narrowed]),
            wf(vec![step("scope")]),
        ] {
            assert!(
                !convertibility_for_stored_packet(&before, &after, &at, &everything).is_automatic(),
                "{after:?}"
            );
        }
    }
}
