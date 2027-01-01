//! The yard status read-model — "what is the yard doing, and why?"
//! answered from live system-of-record data, server-side, in one shape.
//!
//! WHY THIS EXISTS. The operating model is registry data, but until this
//! surface an operator learning where a train sat — and, when it was
//! stuck, WHY — had to SSH and read a journal or a step's metadata by
//! hand. On 2026-09-02 two merged trains sat four hours at the
//! playground-deploy step because the deploy had silently refused a
//! dirty tree; the reason was written to `deployed.metadata.deploy_blocked`
//! and read by nobody. This module surfaces that reason, and the rest of
//! the yard's live state, as a computed payload the SPA renders directly.
//!
//! PURE BY DESIGN. Everything here is a function of data already in the
//! record — pr-train Jobs and their steps, the loading-dock queue, the
//! cadence rows, the delivery policy. It invents no thresholds of its
//! own: the boarding predicate's numbers come from the cadence rows and
//! the alarm thresholds from the delivery policy, so the page shows
//! current registry truth rather than folklore. The HTTP handler
//! (`http::yard`) is a thin adapter that reads those rows and calls
//! [`build_status`]; the decision logic lives here where a test can pin
//! it without a database.
//!
//! NOT A SECOND CONDUCTOR. This describes the cadence rules and the
//! current dock depth so an operator can read "boards at 4 parked or
//! 06:00/18:00 UTC; 2 parked now". It deliberately does NOT reimplement
//! the conductor's claim/cooldown decision (`boss train cadence`'s
//! `due_window`) — duplicating that decision would be a second copy that
//! drifts from the one that actually boards trains. It reports the rule,
//! not the verdict.

use boss_core::job::{Job, JobStatus, Step, StepStatus};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cadence::{CadenceRuleRow, LastFiring};
use crate::delivery::DeliveryPolicyRow;
use crate::landing;
use crate::stranded;

/// A pr-train's step vocabulary, addressed by spec slug with a title
/// fallback. The conductor writes these steps; the meaning is in the
/// slug/title, not the generic `trigger`/`task`/`outcome` kind. ONE
/// definition of each pair so a rename in the workflow is a rename here.
struct StepKey {
    slug: &'static str,
    title: &'static str,
}

const COLLECT: StepKey = StepKey {
    slug: "collect",
    title: "Collect what is ready to board",
};
const PR: StepKey = StepKey {
    slug: "pr",
    title: "Open the batched PR",
};
const CI: StepKey = StepKey {
    slug: "ci",
    title: "CI verdict",
};
const MERGED: StepKey = StepKey {
    slug: "merged",
    title: "Merged into main",
};
const DEPLOYED: StepKey = StepKey {
    slug: "deployed",
    title: "Deployed to the playground",
};
const CONVERGED: StepKey = StepKey {
    slug: "converged",
    title: "Cluster converged",
};
const ARRIVED: StepKey = StepKey {
    slug: "arrived",
    title: "Train arrived",
};
const CANCELLED: StepKey = StepKey {
    slug: "cancelled",
    title: "Cancelled",
};
/// Not a train step: the step a parked CAR waits at, and the one place
/// the dock brake (`metadata.hold`) is written. The title half comes
/// from [`crate::car::REVIEW`], which `boss park`, the auto-park handler
/// and the conductor's own `find_step` already address it by, so a
/// rename in the workflow moves every end together (CLAUDE.md §9a).
const REVIEW: StepKey = StepKey {
    slug: "review",
    title: crate::car::REVIEW,
};

/// Find a step by its slug, falling back to its title — the same
/// addressing the conductor's `find_step` uses, so the two ends agree on
/// which step is which.
fn find_step<'a>(steps: &'a [Step], key: &StepKey) -> Option<&'a Step> {
    steps
        .iter()
        .find(|s| s.spec_slug.as_deref() == Some(key.slug) || s.title == key.title)
}

fn is_done(step: Option<&Step>) -> bool {
    step.is_some_and(|s| s.status == StepStatus::Completed)
}

/// Does this open train hold the single track? Only while it is
/// PRE-MERGE — its `merged` step not completed. A merged train's content
/// is on main: the next consist merges on top of it and the earlier
/// train converges by ancestry, so a train the board already renders as
/// deploying or CONVERGING must not also read as a track hold. That
/// double reading is how a merged train whose boot failed held the
/// fix-forward car out of the yard, twice, on 2026-09-07 (f3796323).
/// Fails closed: no `merged` step is pre-merge.
///
/// Twin: the conductor's `train::holds_the_track` (boss-cli) reads the
/// same rule off the API's JSON — the typed read model and that JSON
/// cannot share one signature, so each side's test names the other
/// (CLAUDE.md §9a).
pub(crate) fn holds_the_track(steps: &[Step]) -> bool {
    !is_done(find_step(steps, &MERGED))
}

/// A step's `completed_at` metadata stamp — the conductor writes it on
/// completion. Not `completed_on` (date-only); the RFC3339 instant is
/// what makes journey timings derivable.
fn completed_at(step: Option<&Step>) -> Option<&str> {
    step?.metadata.get("completed_at").and_then(Value::as_str)
}

/// The boarding instant: the `collect` step's `completed_at`. That is
/// the stamp the conductor's arrival report reads as `boarded_at`
/// (boss-cli `train::arrival_report`), so the yard and the report name
/// one moment. `assemble` and `pr` complete in the same board pass and
/// carry the same stamp, but `collect` is the step that MEANS boarded.
fn boarded_at(steps: &[Step]) -> Option<&str> {
    completed_at(find_step(steps, &COLLECT))
}

fn meta_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// An RFC3339 stamp as a UTC instant. `None` for anything that does not
/// parse, so a malformed stamp reads as "no stamp", never as a guess.
fn parse_instant(s: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| t.with_timezone(&chrono::Utc))
}

/// Where a train sits and, if it is stuck, why — the whole point.
///
/// Ordered by distance travelled: the phase is the furthest step the
/// train has reached but not passed. `Blocked` is not a phase of its own
/// — a train blocked at deploy is still `Deploying`, with a `block`
/// attached — because the phase says WHERE and the block says WHY, and
/// conflating them would hide one behind the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TrainPhase {
    /// Assembling the consist — before the PR opens.
    Boarding,
    /// PR open, CI has not returned a verdict yet.
    AwaitingCi,
    /// CI green (or done), waiting for the merge to land.
    AwaitingMerge,
    /// Merged, deploying to the playground.
    Deploying,
    /// Deployed, waiting for the cluster to converge on the merge.
    Converging,
    /// Terminal — the train arrived (or this version's finish line,
    /// `deployed`, is reached on a pre-converged workflow).
    Arrived,
}

impl TrainPhase {
    /// IS THE TRAIN IN TRANSIT — merged, so it is on the track: deploying,
    /// converging, or arrived and not yet closed. Before the merge a train
    /// is made up at the dock or under test at the gates (design e765b3fc
    /// §2a, car R1). THE ONE DEFINITION (backlog 3eddffc4): the map's
    /// track region (`regions::train_region`) and `boss orient`'s IN
    /// TRANSIT (through [`in_transit`]) both read it, because on
    /// 2026-10-01 orient listed a train at its CI verdict IN TRANSIT
    /// while the track read "no train in transit".
    pub fn in_transit(self) -> bool {
        matches!(
            self,
            TrainPhase::Deploying | TrainPhase::Converging | TrainPhase::Arrived
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            TrainPhase::Boarding => "boarding",
            TrainPhase::AwaitingCi => "awaiting CI",
            TrainPhase::AwaitingMerge => "awaiting merge",
            TrainPhase::Deploying => "deploying",
            TrainPhase::Converging => "awaiting cluster convergence",
            TrainPhase::Arrived => "arrived",
        }
    }
}

/// The reason a train is not moving, surfaced from the record that held
/// it. Each variant names a fact the conductor wrote down somewhere an
/// operator had no reason to look.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum TrainBlock {
    /// `deployed.metadata.deploy_blocked` — the deploy refused a dirty
    /// or off-main tree. `since` is when the refusal began. THE buried
    /// fact this whole surface exists to expose.
    DeployBlocked {
        reason: String,
        since: Option<String>,
    },
    /// `ci.metadata.result == "failing"` before the merge — a red PR
    /// does not merge, so the train cannot advance until someone looks.
    CiRed { checks: Option<String> },
    /// `job.metadata.converge_alarm_filed` — the cluster has not
    /// converged past the delivery policy's threshold; a packet was
    /// filed and had nowhere to show until now.
    ConvergeOverdue,
    /// `job.metadata.stalled_since` — no step completed inside the
    /// policy's stall window.
    Stalled { since: String },
    /// The train crossed the boarding bound with its PR step still open.
    PrePrStalled { since: String },
}

/// One train's row in the yard status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrainStatus {
    pub id: String,
    pub title: String,
    pub phase: TrainPhase,
    /// The step the train currently sits at (the first ready/active
    /// one), for the operator who wants the exact step — its title with
    /// its status beside it ([`standing_at`]), because a perfect-tense
    /// title alone reads as done (648a68a9).
    pub at_step: Option<String>,
    /// Why it is not moving, when it is not. Prominent by being its own
    /// field rather than buried in a step's metadata.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block: Option<TrainBlock>,
    /// The CI verdict recorded on the `ci` step: `green` / `failing` /
    /// `null` (no verdict yet).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ci_result: Option<String>,
    /// The forge PR url, once the `pr` step opened it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    /// How many cars boarded (from `metadata.boarded_jobs`).
    pub car_count: usize,
    /// How this train ships — `metadata.delivery_channel`, the heaviest
    /// of its cars' (data < config < software < infra), stamped by the
    /// conductor at board beside `boarded_jobs` (cffef553, 2026-09-15).
    /// The yard names it: 'data train · 1 car'. `None` for a train
    /// boarded before the stamp existed, or a stamp naming no channel
    /// the order knows — drawn as nothing, never guessed into software:
    /// unlike a car, an old train has no default worth asserting.
    /// `#[serde(default)]` so an older payload still deserializes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// When the cars boarded — the `collect` step's `completed_at`, the
    /// conductor's own RFC3339 stamp — so the page can say "aboard
    /// since". `None` until the collect completes, or when it carries
    /// no stamp. The same instant `journey_seconds` starts from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boarded_at: Option<String>,
    /// When this train is expected to arrive — or why that cannot be
    /// said. The gates panel beside it has carried a measured
    /// `typical_seconds` for months; trains never got the equivalent,
    /// and the cost landed on the operator, who had to ask a human
    /// whether a 20-minute transit was normal. See [`train_eta`]: the
    /// figure is measured from arrived trains only, and it names the leg
    /// it covers. `#[serde(default)]` so an older payload deserializes
    /// to "no estimate was computed" rather than failing the page.
    #[serde(default)]
    pub eta: TrainEta,
}

/// The first ready-or-active step — the exact place the train sits —
/// as [`standing_at`] spells it, the phrase `boss orient` prints too.
///
/// EXCEPT AT THE MERGE. A train standing at `merged` with its `ci` step
/// completed is spelled by [`awaiting_merge`] from that completed step's
/// verdict — the live one on the job (`ci_verdict_latest`) when the
/// conductor has noticed it move — never by the `merged` step's title:
/// "DEPARTED — merged into main (ready, not yet done)" still read as
/// departed for trains f7bd1e9d and 02801b05, red and never going to
/// merge (a2d4d842).
fn at_step(job_md: &Value, steps: &[Step]) -> Option<String> {
    let at = steps
        .iter()
        .find(|s| matches!(s.status, StepStatus::Ready | StepStatus::Active))?;
    let ci = find_step(steps, &CI).filter(|s| s.status == StepStatus::Completed);
    let at_merge = at.spec_slug.as_deref() == Some(MERGED.slug) || at.title == MERGED.title;
    if at_merge && let Some(ci) = ci {
        let verdict = meta_str(job_md, "ci_verdict_latest")
            .or_else(|| meta_str(&ci.metadata, "result"))
            .unwrap_or("unknown");
        return Some(awaiting_merge(
            verdict,
            meta_str(&ci.metadata, "checks"),
            meta_str(&ci.metadata, "train_gate"),
        ));
    }
    let status = if at.status == StepStatus::Ready {
        "ready"
    } else {
        "active"
    };
    Some(standing_at(&at.title, status))
}

/// Where a train stands when its CI has spoken and its merge has not
/// happened: the verdict, the failing checks by name when it is red,
/// and that it has NOT merged — the one fact the `merged` step's
/// perfect-tense title could never say. `checks` is the `ci` step's
/// `name:CONCLUSION, …` summary; `gate_line` its `train_gate` line,
/// which names the train gate as the failing half when the forge's
/// checks name none. `boss orient` calls this on raw JSON, so the
/// terminal and the yard say the same words.
pub fn awaiting_merge(verdict: &str, checks: Option<&str>, gate_line: Option<&str>) -> String {
    match verdict {
        "failing" => {
            let mut failed: Vec<&str> = checks
                .unwrap_or_default()
                .split(", ")
                .filter_map(|c| c.trim().rsplit_once(':'))
                .filter(|(_, conclusion)| *conclusion == "FAILURE")
                .map(|(name, _)| name)
                .collect();
            if failed.is_empty() && gate_line.is_some_and(|g| g.starts_with("train gate: RED")) {
                failed.push("train gate");
            }
            if failed.is_empty() {
                "CI verdict RED — not merged".to_string()
            } else {
                format!("CI verdict RED ({} failed) — not merged", failed.join(", "))
            }
        }
        "green" => "CI verdict green — not merged yet".to_string(),
        other => format!("CI verdict {other} — not merged"),
    }
}

/// A step a packet is STANDING AT, spelled so its name cannot be read
/// as the fact it names: the title, with the step's own status beside
/// it. Step titles are written in the perfect tense by house convention
/// — 169 of 328 across the 57 published Workflows end in `-ed`
/// (measured 2026-09-22) — which reads true of a completed step and
/// false of one the packet is waiting at. `boss orient` printed
/// `at: In transit — cluster converged` while that step was READY
/// (train 8b365d83), and the operator spent minutes hunting a second
/// defect behind a fix that had worked; on 2026-09-23 the yard showed
/// `DEPARTED — merged into main` for train 47391bfc while main had not
/// moved, and it was read as done (648a68a9). The titles are right and
/// stay; the fix is here, in the one phrase every renderer of "where it
/// stands" shares — the yard status, the borders, `boss orient`.
pub fn standing_at(title: &str, status: &str) -> String {
    format!("{title} ({status}, not yet done)")
}

/// Whether an open train with these steps is IN TRANSIT — merged, on the
/// track ([`TrainPhase::in_transit`]). The reader for a caller holding
/// steps rather than a phase: `boss orient` deserializes the train's
/// steps and asks this, so the map and orient answer one question.
pub fn in_transit(steps: &[Step]) -> bool {
    phase_of(steps).in_transit()
}

/// The phase a train is in: the furthest step reached. A train whose
/// `converged` step is absent (a pre-converged workflow version) treats
/// `deployed` done as arrival — its finish line, honestly, so its
/// absence is not read as "stuck".
fn phase_of(steps: &[Step]) -> TrainPhase {
    let has_converged = find_step(steps, &CONVERGED).is_some();
    if is_done(find_step(steps, &ARRIVED))
        || (is_done(find_step(steps, &DEPLOYED)) && !has_converged)
        || (has_converged && is_done(find_step(steps, &CONVERGED)))
    {
        return TrainPhase::Arrived;
    }
    if is_done(find_step(steps, &DEPLOYED)) {
        return TrainPhase::Converging;
    }
    if is_done(find_step(steps, &MERGED)) {
        return TrainPhase::Deploying;
    }
    if is_done(find_step(steps, &PR)) {
        // CI and merge run in parallel off the PR. If CI has a verdict
        // but the merge hasn't landed, it is awaiting the merge;
        // otherwise it is awaiting CI.
        if is_done(find_step(steps, &CI)) {
            return TrainPhase::AwaitingMerge;
        }
        return TrainPhase::AwaitingCi;
    }
    TrainPhase::Boarding
}

/// The block on a train, if any — read from the exact record the
/// conductor wrote it to. Order matters: a deploy block is the most
/// specific and most-recently-buried, so it wins over the coarser
/// stall/converge latches when both are present.
fn block_of(
    job: &Job,
    steps: &[Step],
    phase: TrainPhase,
    stall_before: Option<chrono::DateTime<chrono::Utc>>,
    now: Option<chrono::DateTime<chrono::Utc>>,
) -> Option<TrainBlock> {
    // A deploy block lives on the `deployed` step and is meaningful only
    // while that step has not completed — a completed deploy cleared it
    // by advancing, even though the keys are not erased.
    let deployed = find_step(steps, &DEPLOYED);
    if !is_done(deployed)
        && let Some(reason) = deployed.and_then(|s| meta_str(&s.metadata, "deploy_blocked"))
    {
        return Some(TrainBlock::DeployBlocked {
            reason: reason.to_string(),
            since: deployed
                .and_then(|s| meta_str(&s.metadata, "deploy_blocked_since"))
                .map(str::to_string),
        });
    }
    // A returned red verdict is trouble until the train leaves — after
    // the merge the content has landed and the lamp is history.
    let ci = find_step(steps, &CI);
    if matches!(
        phase,
        TrainPhase::Boarding | TrainPhase::AwaitingCi | TrainPhase::AwaitingMerge
    ) && ci.and_then(|s| meta_str(&s.metadata, "result")) == Some("failing")
    {
        return Some(TrainBlock::CiRed {
            checks: ci
                .and_then(|s| meta_str(&s.metadata, "checks"))
                .map(str::to_string),
        });
    }
    // The conductor filed an urgent packet about this train's
    // convergence and then had nowhere to show it.
    let md = &job.metadata;
    if md.get("converge_alarm_filed").is_some_and(truthy) {
        return Some(TrainBlock::ConvergeOverdue);
    }
    if job.status == JobStatus::Open
        && phase == TrainPhase::Boarding
        && let Some(now) = now
        && let Some(opened) = crate::train_stall::pre_pr_stall_since(
            find_step(steps, &PR).is_some_and(|step| step.status == StepStatus::Skipped),
            job.opened_at,
            meta_str(md, "opened_at"),
            now,
            crate::train_stall::PRE_PR_ORPHAN_MINUTES,
        )
    {
        return Some(TrainBlock::PrePrStalled {
            since: opened.to_rfc3339(),
        });
    }
    // Stalled: no step completed inside the policy's stall window.
    if let Some(since) = meta_str(md, "stalled_since").filter(|s| !s.is_empty()) {
        return Some(TrainBlock::Stalled {
            since: since.to_string(),
        });
    }
    // DERIVED STALL — every check above reads a flag the CONDUCTOR
    // writes, so a conductor that cannot run makes every train it is
    // failing to move look healthy. On 2026-09-04 train #198 sat at
    // `converged` for 2h21m against a 2h policy showing block: None,
    // because the reconcile that stamps `stalled_since` was itself what
    // was down. CLAUDE.md: "an alarm that reports through its subject
    // dies with it."
    //
    // The read-model already holds the step stamps and the policy, so it
    // can answer without asking. An arrived train is never stalled; a
    // train with no completion stamps yields nothing rather than a guess.
    if phase != TrainPhase::Arrived
        && let Some(deadline) = stall_before
        && let Some(newest) = newest_completion(steps)
        && newest < deadline
    {
        return Some(TrainBlock::Stalled {
            since: newest.to_rfc3339(),
        });
    }
    None
}

/// The most recent `completed_at` across a train's steps — how long it
/// has been standing still. Steps without the stamp are skipped rather
/// than treated as ancient.
fn newest_completion(steps: &[Step]) -> Option<chrono::DateTime<chrono::Utc>> {
    steps
        .iter()
        .filter_map(|s| s.metadata.get("completed_at").and_then(Value::as_str))
        .filter_map(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&chrono::Utc))
        .max()
}

/// A metadata flag written as either `true` or the string `"true"`
/// (the conductor's PATCH merges write bools; older writes wrote
/// strings) — accept both.
fn truthy(v: &Value) -> bool {
    v.as_bool() == Some(true) || v.as_str() == Some("true")
}

/// Build one train row from its Job and steps.
///
/// `eta` is what the arrived population measured ([`eta_basis`]),
/// computed once per status build and passed in so every train on the
/// board is measured against the same history.
pub fn train_status(
    job: &Job,
    steps: &[Step],
    stall_before: Option<chrono::DateTime<chrono::Utc>>,
    eta: &EtaBasis,
    now: Option<chrono::DateTime<chrono::Utc>>,
) -> TrainStatus {
    let phase = phase_of(steps);
    let car_count = job
        .metadata
        .get("boarded_jobs")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    TrainStatus {
        id: job.id.to_string(),
        title: job.title.clone(),
        phase,
        at_step: at_step(&job.metadata, steps),
        block: block_of(job, steps, phase, stall_before, now),
        ci_result: find_step(steps, &CI)
            .and_then(|s| meta_str(&s.metadata, "result"))
            .map(str::to_string),
        pr_url: find_step(steps, &PR)
            .and_then(|s| meta_str(&s.metadata, "pr_url"))
            .map(str::to_string),
        car_count,
        channel: train_channel(&job.metadata).map(str::to_string),
        boarded_at: boarded_at(steps).map(str::to_string),
        eta: train_eta(steps, eta, now),
    }
}

/// The four delivery channels, lightest first — the labels
/// `boss-cli/src/channels.rs::DeliveryChannel::label` writes and
/// `apps/web/.../yard.ts::DELIVERY_CHANNELS` lays sidings for. A fact
/// that lives three times; this copy is the read-side guard, so a stamp
/// that names none of them is `None` rather than a fifth siding.
const DELIVERY_CHANNELS: [&str; 4] = ["data", "config", "software", "infra"];

/// The channel stamped on a train's metadata, when it names one.
fn train_channel(md: &Value) -> Option<&str> {
    meta_str(md, "delivery_channel").filter(|c| DELIVERY_CHANNELS.contains(c))
}

/// One parked car on the loading dock.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DockCar {
    pub id: String,
    /// Display headline. A recorded green re-gate can narrow its scope
    /// while the packet's opening title remains available on the car.
    pub title: String,
    pub branch: Option<String>,
    /// The car's `opened_on` — parked-since, date-level. The finer
    /// step-level "parked since review became ready" is the queue-age
    /// lens; the dock row carries the packet's own stamp.
    pub parked_since: String,
    /// How many red trains have released this car — the conductor's
    /// `red_trains` stamp, absent = 0. On the ROW, not derived by a
    /// surface: the dock station stops listing a held car (36c3d4ca), so
    /// the yard's held lane is drawn from [`HeldCar`] alone, and a row
    /// without the count showed a twice-struck car as its reason sentence
    /// with the strike itself invisible (ac80357b). `default` so a row
    /// from an older server reads back as 0 rather than failing to parse.
    #[serde(default)]
    pub red_trains: u32,
}

pub fn dock_car(job: &Job) -> DockCar {
    DockCar {
        id: job.id.to_string(),
        title: crate::car::regate_title(&job.metadata).unwrap_or_else(|| job.title.clone()),
        branch: meta_str(&job.metadata, "branch").map(str::to_string),
        parked_since: job.opened_on.to_string(),
        red_trains: red_trains_of(&job.metadata),
    }
}

/// Release-step evidence visible at the dock while the loading-dock
/// station's queue is still defined by its Review-step predicate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DockReleaseRow {
    #[serde(flatten)]
    pub car: DockCar,
    pub reasons: Vec<String>,
}

/// The Review hold still stands when a phased car has not transferred it.
/// Keep its dock wording shared with the CLI's fallback for older servers.
pub fn dock_review_hold(car: &Value) -> Option<String> {
    let metadata = &crate::car_release::review_step(car)?["metadata"];
    let why = stranded::marked(metadata, "hold")?;
    Some(if crate::car_release::release_phase(car).is_some() {
        format!("Review step still held: {why}")
    } else {
        why
    })
}

/// The dock can show a phased car that matches the station's packet
/// clauses even after its Review step stops matching the queue.
pub(crate) fn dock_release_row_for(
    predicate: &crate::station_queue::StationPredicate,
    job: &Job,
    steps: &[Step],
) -> Option<DockReleaseRow> {
    predicate
        .job_fields_match(&job.kind, &job.status, &job.tags, &job.metadata)
        .then(|| dock_release_row(job, steps))
        .flatten()
}

fn dock_release_row(job: &Job, steps: &[Step]) -> Option<DockReleaseRow> {
    if job.status != JobStatus::Open {
        return None;
    }
    let mut car = serde_json::to_value(job).ok()?;
    car["steps"] = serde_json::to_value(steps).ok()?;
    let phase = crate::car_release::release_phase(&car).filter(|_| crate::car::is_parked(&car))?;
    let metadata = &phase["metadata"];
    let mut reasons = Vec::new();
    // Authority can still be on Review after the separate Release phase opens.
    if let Some(why) = dock_review_hold(&car) {
        reasons.push(why);
    }
    if let Some(review) = crate::car_release::review_step(&car) {
        let review_md = &review["metadata"];
        if crate::car::has_operator_stop(review_md) {
            let why = meta_str(review_md, crate::car::OPERATOR_STOP)
                .map(str::trim)
                .filter(|why| !why.is_empty());
            reasons.push(match why {
                Some(why) => format!("Review step still stopped by an operator: {why}"),
                None => "Review step still stopped by an operator".into(),
            });
        }
        if let Some(reservation) = review_md.get(crate::car::RELEASER) {
            let by = reservation
                .as_str()
                .map(str::trim)
                .filter(|by| !by.is_empty());
            reasons.push(match by {
                Some(by) => format!("Review step still reserved for {by}"),
                None => "Review step still carries an unread release reservation".into(),
            });
        }
    }
    if let Some(why) = stranded::marked(metadata, "hold") {
        reasons.push(format!("Release step held: {why}"));
    }
    if crate::car::has_operator_stop(metadata) {
        let why = stranded::marked(metadata, crate::car::OPERATOR_STOP)
            .unwrap_or_else(|| "no reason recorded".into());
        reasons.push(format!("Release step stopped by an operator: {why}"));
    }
    reasons.extend(crate::car::car_stop(&job.metadata));
    if reasons.is_empty() {
        let receipt = crate::car::select_receipt(&car);
        let head = receipt
            .as_ref()
            .and_then(|receipt| receipt["head"].as_str())
            .unwrap_or_default();
        reasons.push(
            match crate::car_release::boards_on_its_release(&car, head) {
                Ok(()) => format!(
                    "Released at gated head {}",
                    &head[..head.floor_char_boundary(8)]
                ),
                Err(reason) => reason,
            },
        );
    }
    if let Some(red) = crate::dock_red::regate_red(&job.metadata) {
        reasons.push(red.reason());
    }
    Some(DockReleaseRow {
        car: dock_car(job),
        reasons,
    })
}

/// The `red_trains` stamp as a count. Only a non-negative integer is a
/// strike count — a negative, a string, or a fraction reads as 0, the
/// same reading the client's `redTrainsOf` gives (2bb0d014), so a
/// malformed stamp cannot paint a car struck. Shared with the
/// assignments rows ([`crate::port::AssignmentRow::red_trains`]) so My
/// Day and the yard read one stamp one way (d6e53a35).
pub(crate) fn red_trains_of(metadata: &Value) -> u32 {
    red_trains_count(metadata.get("red_trains"))
}

/// The stamp's VALUE as a count — the half of [`red_trains_of`] the
/// Postgres assignments JOIN needs, since it selects
/// `metadata -> 'red_trains'` rather than the whole document.
pub(crate) fn red_trains_count(stamp: Option<&Value>) -> u32 {
    stamp
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0)
}

/// A car ON the dock that CANNOT board: parked, gated green, and held by
/// an operator who wrote `hold` on its review step — a car whose branch
/// is correct but whose world is not (a node cordoned under it, an
/// orphaned object to delete first, a companion car it must land with).
///
/// WHY A LANE OF ITS OWN, beside [`HeldGreen`] rather than inside it.
/// Both answer "what cannot move", and they are DIFFERENT answers: a
/// held GREEN has no car at all and is released by filing one; a held
/// CAR is standing on the dock and is released by clearing the marker.
/// Every surface would have to branch on a discriminator to say the
/// right sentence, which is a union wearing a list's clothes. The field
/// names settle it: `HeldGreen`'s `packet_id` is a gate-run and its
/// `since` is when that gate-run opened, while a held car's packet is
/// the ship-a-change and its stamp is when the car parked. One list
/// holding both would carry two meanings under one name — the drift §9a
/// exists to stop, in its worst form. What they genuinely share is the
/// MARKER reading, and that is shared: [`crate::stranded::marked`].
///
/// It is a [`DockCar`] plus its reason, flattened, so the wire shape is
/// a dock row and a surface draws it with the fields it already draws
/// parked cars with.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeldCar {
    /// The dock row itself — same derivation as a parked car's.
    #[serde(flatten)]
    pub car: DockCar,
    /// Why it cannot board: the `hold` marker's text, or "no reason
    /// recorded" for a bare `hold: true`.
    pub reason: String,
    /// WHICH brake holds it — an operator's `hold`, or a red dock
    /// re-gate — decided once, here, by [`dock_lanes`], so the dock
    /// region names the kind without re-reading the car (backlog
    /// 3eddffc4). Absent on an older payload → an operator's hold.
    #[serde(default)]
    pub kind: CarHoldKind,
    /// What a release of this car rests on — its review, the verdict,
    /// the head that review read against the head the hold was placed
    /// at, the reviewer's SAFE line and models — and the release door's
    /// own answer, asked now (backlog ed8e5c85). Filled by the yard
    /// status handler for an operator's hold, which is the hold a review
    /// releases. `None` here in the pure read-model, for a red re-gate,
    /// and on a payload from an older server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<crate::car_release::Decision>,
    /// What the car is owed next — a repair, a re-review, a first review,
    /// a release, or a named releaser — read from its heads and verdicts
    /// by [`held_car_owed`] (backlog 8493ca22). Filled by the yard status
    /// and map handlers, which read the reviewer's run; `None` in the pure
    /// read-model, when a fact is missing, and on an older payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owed: Option<HeldCarOwed>,
    /// The release rule's own record of why it LEFT this car held — the
    /// door's refusal as the door said it, written once on the review
    /// step as [`crate::car::AUTO_RELEASE`] (backlog 60993cda). A held
    /// car the rule tried and failed to release looked the same as one
    /// nobody tried; "a troubled packet must look troubled". `None` when
    /// the rule never refused this car, and on an older payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_release: Option<AutoRelease>,
    /// The carrier car this car is FOLDED into ([`car_folded_into`],
    /// design 2f75d67d Q1, backlog 6e6ab9ac): it lands when that car
    /// lands, and no Release lifts it. A fold reuses the `hold`, and a
    /// car already held when it was folded keeps its own reason, so the
    /// reason alone does not say so. The review cell's release decision
    /// names the fold too (`car_fold::refuse_release`), but only for an
    /// operator-held car the viewer can read (`http::release`); this
    /// field is the row's own and does not depend on that per-car read
    /// (review b639b5cf F2). `None` for every other car, and on an older
    /// payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folded_into: Option<String>,
    /// How the carrier in [`Self::folded_into`] was SPENT without landing
    /// ([`crate::car_fold::carrier_spent`], design 2f75d67d D2): a car
    /// folded into it will not land with it, and no rule retires it.
    /// Filled by the yard status handler, which reads the carrier
    /// (`http::release`); `None` in the pure read-model, for a carrier in
    /// flight or landed, for one this viewer cannot read — an unread
    /// carrier is not evidence of a spent one — and on an older payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carrier_spent: Option<String>,
    /// The car this car's work LANDED in, when only a person may end it
    /// ([`crate::car_fold::landed_carriage`], backlog 36845335): it owes
    /// main nothing and must not be released. Filled by the yard status
    /// handler, which reads the carrier and its train; `None` in the pure
    /// read-model, for every other car, and on an older payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed_in: Option<LandedIn>,
}

/// Where a held car's work landed, and whether this viewer may close it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandedIn {
    /// The full id of the car that carried it.
    pub carrier: String,
    /// Why the close door would refuse this viewer, in its words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
}

/// What a held car is owed next, read from its heads and verdicts
/// ([`held_car_owed`], backlog 8493ca22). On 2026-11-27 the dock read
/// every recorded CHANGES as "awaiting repair" when 15 of 18 such cars
/// had moved past it and were owed a re-review, and the cars owed a first
/// review, a release or a named releaser were not told apart at all, so
/// the dock's real constraint was invisible. Each class names who acts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HeldCarOwed {
    /// The builder: a CHANGES verdict read the head the hold stands at.
    Repair,
    /// A reviewer: the standing verdict read another head, or a RELEASE
    /// whose run the step no longer names (a freed RELEASE is owed a fresh
    /// review, [`crate::car_release::verdict_stands`]).
    ReReview,
    /// A reviewer: the review step has no reviewer of record at all.
    FirstReview,
    /// The release: a RELEASE that still stands read the held head.
    Release,
    /// The named releaser ([`crate::car_release::reserved_for`]): no
    /// reviewer is owed to a reserved car ([`crate::car_release::review_reserved`]).
    Reserved,
}

impl HeldCarOwed {
    /// Every class, in the order the dock counts them.
    pub const ALL: [HeldCarOwed; 5] = [
        HeldCarOwed::Repair,
        HeldCarOwed::ReReview,
        HeldCarOwed::FirstReview,
        HeldCarOwed::Release,
        HeldCarOwed::Reserved,
    ];

    /// The words the dock's count uses: "3 owed a repair".
    pub fn label(self) -> &'static str {
        match self {
            HeldCarOwed::Repair => "owed a repair",
            HeldCarOwed::ReReview => "owed a re-review",
            HeldCarOwed::FirstReview => "owed a first review",
            HeldCarOwed::Release => "owed a release",
            HeldCarOwed::Reserved => "reserved for a named releaser",
        }
    }
}

/// PURE: what a held `car` is owed, read from its heads and verdicts
/// (backlog 8493ca22). `run` is the packet of the car's reviewer of
/// record ([`crate::car_release::reviewer_of_record`]: the run the review
/// step names, else the run `boss step release` freed it from), or, when
/// that run ended without a verdict, the run whose verdict it hid
/// ([`crate::car_release::newest_verdict_run`], backlog 44e257f0), or
/// `None` when the caller could not read it.
///
/// - a repair when a CHANGES read the head the hold stands at, whoever
///   releases the car after it;
/// - reserved when the review step names a releaser;
/// - a first review when the step has no reviewer of record;
/// - a re-review when the standing verdict, CHANGES or RELEASE, read
///   another head, or the RELEASE's run was freed from the step
///   (ab9cd9be: car 51a5d09e, released at an older head, read nothing);
/// - a re-review too when that RELEASE is spent
///   ([`crate::car_release::release_spent`]) and the later hold names a
///   head: the dispatch door admits a fresh review there;
/// - a release when a standing RELEASE read the held head;
/// - nothing when a spent RELEASE's later hold names no head: it waits for
///   that hold's own reason, which the row's release refusal gives;
/// - nothing when a fact is missing: an unread or foreign run, a run with
///   no verdict yet, an unrecorded or abbreviated head. An unread run is
///   not a car owed nothing, and never a first review.
///
/// ONE judgement, read by the yard's held row, the dock's count
/// ([`crate::regions`]) and the gates' feed ([`crate::station_feed`],
/// backlog f70c4726), so the feed names, beside its count and never in it
/// (6e5570d0), only cars the yard draws as owed a repair. It used to read
/// the run the step names now, so a car whose reviewer's claim was freed
/// after its CHANGES read no repair at all (6618b3c6: car 0966b9e0).
pub fn held_car_owed(car: &Value, run: Option<&Value>) -> Option<HeldCarOwed> {
    use crate::car_release::{self, REVIEW_KEY};
    let text = |v: &Value, pointer: &str| -> Option<String> {
        v.pointer(pointer)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let hold = car_release::holdable(car).ok()?;
    stranded::marked(hold.get("metadata")?, "hold")?;
    let reserved = car_release::reserved_for(car).is_some();
    let Some(of_record) = car_release::reviewer_of_record(car) else {
        return Some(if reserved {
            HeldCarOwed::Reserved
        } else {
            HeldCarOwed::FirstReview
        });
    };
    let run = run?;
    let run_id = run.get("id")?.as_str()?;
    let review = run.get("metadata")?.get(REVIEW_KEY)?;
    let verdict = text(run, &format!("/metadata/{REVIEW_KEY}/verdict"))?;
    if run.get("kind").and_then(Value::as_str) != Some("agent-run")
        || (run_id != of_record && !car_release::opened_on_review(run, car.get("id")?.as_str()?))
        || review.get("car") != car.get("id")
        || car_release::builder_run(car) == Some(run_id)
    {
        return None;
    }
    let at_held_head = || {
        car_release::reviewed_head_matches(
            car_release::hold_sha(car)?,
            &text(run, &format!("/metadata/{REVIEW_KEY}/reviewed_sha"))?,
        )
    };
    match verdict.as_str() {
        "changes" => match at_held_head()? {
            true => Some(HeldCarOwed::Repair),
            false if reserved => Some(HeldCarOwed::Reserved),
            false => Some(HeldCarOwed::ReReview),
        },
        car_release::RELEASE if reserved => Some(HeldCarOwed::Reserved),
        car_release::RELEASE if !car_release::verdict_stands(car, run_id, &verdict) => {
            Some(HeldCarOwed::ReReview)
        }
        car_release::RELEASE if car_release::release_spent(car, run_id) => {
            car_release::hold_sha(car).map(|_| HeldCarOwed::ReReview)
        }
        car_release::RELEASE => match at_held_head()? {
            true => Some(HeldCarOwed::Release),
            false => Some(HeldCarOwed::ReReview),
        },
        _ => None,
    }
}

#[cfg(test)]
mod held_car_owed_tests {
    use super::{HeldCarOwed, held_car_owed};
    use serde_json::{Value, json};

    const CAR: &str = "c0ffee00-0000-4000-8000-000000000000";
    const BUILDER: &str = "b0b0b0b0-0000-4000-8000-000000000000";
    const REVIEWER: &str = "5eed5eed-0000-4000-8000-000000000000";
    const H1: &str = "1111111111111111111111111111111111111111";
    const H2: &str = "2222222222222222222222222222222222222222";

    /// A car held at `H1` whose review step names `REVIEWER`.
    fn car() -> Value {
        json!({"id": CAR, "kind": "ship-a-change",
               "metadata": {"branch": "feat/x", "agent_run": BUILDER},
               "steps": [{"spec_slug": "review", "title": crate::car::REVIEW,
                          "status": "active",
                          "metadata": {"hold": "review required", "hold_sha": H1,
                                       "agent_run": REVIEWER}}]})
    }

    fn run(verdict: &str, reviewed: &str) -> Value {
        json!({"id": REVIEWER, "kind": "agent-run",
               "metadata": {"review": {"car": CAR, "verdict": verdict,
                                       "reviewed_sha": reviewed}}})
    }

    /// The reviewer's claim freed by `boss step release`: the step names
    /// no run, and its release record names the one it freed.
    fn freed(mut car: Value) -> Value {
        let md = &mut car["steps"][0]["metadata"];
        md["agent_run"] = Value::Null;
        md[crate::step_release::KEY] = json!({crate::step_release::FROM_RUN: REVIEWER});
        car
    }

    /// A release `REVIEWER` already gave, under a hold placed after it.
    fn released_then_held(mut car: Value) -> Value {
        car["steps"][0]["metadata"][crate::car::RELEASE] = json!({"sha": H1, "review": REVIEWER});
        car
    }

    fn reserved(mut car: Value) -> Value {
        car["steps"][0]["metadata"][crate::car::RELEASER] = json!("emp-david");
        car
    }

    /// Each class the item names, from the record (backlog 8493ca22):
    /// re-review, repair, first review, release, reserved.
    #[test]
    fn a_held_car_reads_every_owed_class_from_its_heads_and_verdicts() {
        let unreviewed = {
            let mut car = car();
            car["steps"][0]["metadata"]["agent_run"] = Value::Null;
            car
        };
        let cases: [(&str, Value, Option<Value>, Option<HeldCarOwed>); 13] = [
            (
                "changes at the held head",
                car(),
                Some(run("changes", H1)),
                Some(HeldCarOwed::Repair),
            ),
            (
                "changes at an older head",
                car(),
                Some(run("changes", H2)),
                Some(HeldCarOwed::ReReview),
            ),
            // 6618b3c6: car 0966b9e0, freed after its CHANGES, read no repair.
            (
                "freed changes at the held head",
                freed(car()),
                Some(run("changes", H1)),
                Some(HeldCarOwed::Repair),
            ),
            (
                "release at the held head",
                car(),
                Some(run("release", H1)),
                Some(HeldCarOwed::Release),
            ),
            // ab9cd9be: car 51a5d09e, released at an older head, read null.
            (
                "release at an older head",
                car(),
                Some(run("release", H2)),
                Some(HeldCarOwed::ReReview),
            ),
            // A freed RELEASE no longer stands (car_release::verdict_stands).
            (
                "freed release at the held head",
                freed(car()),
                Some(run("release", H1)),
                Some(HeldCarOwed::ReReview),
            ),
            // Its release is spent (car_release::release_spent), so the
            // dispatch door admits a fresh review at the same head.
            (
                "released at the held head, then held again",
                released_then_held(car()),
                Some(run("release", H1)),
                Some(HeldCarOwed::ReReview),
            ),
            (
                "no reviewer of record",
                unreviewed.clone(),
                None,
                Some(HeldCarOwed::FirstReview),
            ),
            (
                "no reviewer, reserved",
                reserved(unreviewed),
                None,
                Some(HeldCarOwed::Reserved),
            ),
            (
                "release, reserved",
                reserved(car()),
                Some(run("release", H1)),
                Some(HeldCarOwed::Reserved),
            ),
            (
                "older changes, reserved",
                reserved(car()),
                Some(run("changes", H2)),
                Some(HeldCarOwed::Reserved),
            ),
            // A repair is the builder's whoever releases after it.
            (
                "changes at the held head, reserved",
                reserved(car()),
                Some(run("changes", H1)),
                Some(HeldCarOwed::Repair),
            ),
            // A run named and not read is not a car owed nothing, and
            // never a first review.
            ("reviewer named, run unread", car(), None, None),
        ];
        for (case, car, run, expected) in cases {
            assert_eq!(held_car_owed(&car, run.as_ref()), expected, "{case}");
        }
    }

    /// A missing or foreign fact answers nothing, never a class.
    #[test]
    fn a_held_car_with_a_missing_fact_is_owed_nothing_judged() {
        let mut foreign = run("changes", H1);
        foreign["metadata"]["review"]["car"] = json!("22222222-0000-4000-8000-000000000000");
        let mut other_run = run("changes", H1);
        other_run["id"] = json!("77777777-0000-4000-8000-000000000000");
        let mut builder_reviewed = car();
        builder_reviewed["steps"][0]["metadata"]["agent_run"] = json!(BUILDER);
        let mut builder_run = run("changes", H1);
        builder_run["id"] = json!(BUILDER);
        let mut unheld = car();
        unheld["steps"][0]["metadata"]["hold"] = Value::Null;
        let mut no_head = car();
        no_head["steps"][0]["metadata"]["hold_sha"] = json!("");
        let mut short_head = car();
        short_head["steps"][0]["metadata"]["hold_sha"] = json!(&H1[..8]);
        let mut held_on_no_head = released_then_held(car());
        held_on_no_head["steps"][0]["metadata"]["hold_sha"] = Value::Null;
        let in_flight = json!({"id": REVIEWER, "kind": "agent-run", "metadata": {}});
        for (case, car, run) in [
            ("a review of another car", car(), foreign),
            ("a run other than the one recorded", car(), other_run),
            ("the builder's own run", builder_reviewed, builder_run),
            ("a car no longer held", unheld, run("changes", H1)),
            ("no recorded hold head", no_head, run("changes", H1)),
            ("an abbreviated hold head", short_head, run("release", H1)),
            (
                "released, then held on no head",
                held_on_no_head,
                run("release", H1),
            ),
            ("a review with no verdict yet", car(), in_flight),
            ("a verdict outside the two", car(), run("maybe", H1)),
        ] {
            assert_eq!(held_car_owed(&car, Some(&run)), None, "{case}");
        }
    }
}

/// The release rule's refusal record on a held car's review step
/// (`{review, outcome, why, by, at}`, written by the dispatcher's
/// `jobs.release_on_review`), as the yard's row carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoRelease {
    /// The reviewer's run the rule asked about.
    pub review: Option<String>,
    /// `refused` — the only outcome the rule records.
    pub outcome: Option<String>,
    /// Why, in the door's (or the rule's) own words.
    pub why: String,
    /// The rule, as `automation:rule:<name>`.
    pub by: Option<String>,
    /// When the rule fired.
    pub at: Option<String>,
}

/// The carrier these steps' car is folded into — the review step's
/// [`crate::car_fold::FOLDED_INTO`], read through the one definition of
/// a marker ([`crate::stranded::marked`]) exactly as
/// [`crate::car_fold::folded_into`] reads it on a packet, so the yard and
/// the fold door agree on which cars are folded (CLAUDE.md §9a).
pub fn car_folded_into(steps: &[Step]) -> Option<String> {
    crate::stranded::marked(
        &find_step(steps, &REVIEW)?.metadata,
        crate::car_fold::FOLDED_INTO,
    )
}

/// The [`AutoRelease`] record on these steps' review step, when there is
/// one. A record not in the rule's shape is still SHOWN, never dropped:
/// its whole text becomes the `why`, so an unreadable note reads as one.
pub fn car_auto_release(steps: &[Step]) -> Option<AutoRelease> {
    let rec = find_step(steps, &REVIEW)?
        .metadata
        .get(crate::car::AUTO_RELEASE)
        .filter(|v| !v.is_null())?;
    let text = |k: &str| {
        rec.get(k)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    Some(AutoRelease {
        review: text("review"),
        outcome: text("outcome"),
        why: text("why").unwrap_or_else(|| format!("an unreadable release-rule record: {rec}")),
        by: text("by"),
        at: text("at"),
    })
}

/// The two brakes that hold a car on the dock ([`dock_lanes`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CarHoldKind {
    /// A `hold` marker on the review step — a person put it there.
    #[default]
    Operator,
    /// The car's dock re-gate went red (`dock_red::regate_red`).
    RegateRed,
}

impl CarHoldKind {
    /// The kind as the dock names it: "on an operator's hold".
    pub fn label(self) -> &'static str {
        match self {
            CarHoldKind::Operator => "on an operator's hold",
            CarHoldKind::RegateRed => "on a red re-gate",
        }
    }
}

/// The dock brake on a car: the `hold` marker on its REVIEW step, read
/// through the one definition of what a marker is
/// ([`crate::stranded::marked`] — `null`, `false` and `""` are NO
/// marker, `true` is a marker with no reason, a non-blank string is the
/// reason).
///
/// Read on the review step ALONE. A `hold` written on some other step is
/// an annotation about that step, and a lane that froze a car over one
/// would turn any note into a brake.
pub fn car_hold_reason(steps: &[Step]) -> Option<String> {
    crate::stranded::marked(&find_step(steps, &REVIEW)?.metadata, "hold")
}

/// The stop on the car itself, on a car whose protocol gives it a Release
/// step. Boarding refuses such a car while its stop stands, and a car with
/// no such step boards whatever is written there
/// ([`crate::car_release::boards_on_its_release`]), so the dock says
/// nothing of that one (backlog 0c35b081).
fn car_stop_before_release(job: &Job, steps: &[Step]) -> Option<String> {
    steps
        .iter()
        .any(|step| step.spec_slug.as_deref() == Some(crate::eligibility::RELEASE_STEP))
        .then(|| crate::car::car_stop(&job.metadata))
        .flatten()
}

/// These steps with the `hold` marker taken off every one of them — the
/// question "would this car be on the dock if nobody had held it?".
///
/// Every step, not only the review step: the station row names the step
/// it cares about, so neutralising the marker everywhere needs no opinion
/// about which one that is. Nothing else is touched — a held car's other
/// metadata is the evidence a reader came for.
pub fn steps_without_hold(steps: &[Step]) -> Vec<Step> {
    steps
        .iter()
        .map(|s| {
            let mut s = s.clone();
            if let Some(obj) = s.metadata.as_object_mut() {
                obj.remove("hold");
            }
            s
        })
        .collect()
}

/// Is this car standing ON the dock, with the hold DISREGARDED?
///
/// The loading-dock row's predicate excludes a held car — 36c3d4ca taught
/// it that a car carrying `hold` on its review step does not board, which
/// is right for BOARDING and wrong for LOOKING: a non-member is listed
/// nowhere, so the held car would disappear from the dock list, from
/// `/api/stations/loading-dock/queue`, and therefore from `boss orient`,
/// while the yard's `held` lane lists only held GATE-RUNS. Nothing would
/// name it at all — the defect class CLAUDE.md §Diagnosis calls "a
/// troubled packet must look troubled".
///
/// So membership is asked twice: as the row states it, and again with the
/// marker stripped. MONOTONE BY CONSTRUCTION — the relaxed question can
/// only ADD members, never drop one the row admits — so this can widen
/// the dock and never narrow it. [`dock_lanes`] then reads the marker
/// once to say which lane the car stands in. No copy of the dock
/// predicate lives here; only the knowledge of which marker the lane
/// turns on, which is this lane's own subject.
pub fn on_the_dock(
    predicate: &crate::station_queue::StationPredicate,
    job: &Job,
    steps: &[Step],
) -> bool {
    predicate.matches(job, steps) || predicate.matches(job, &steps_without_hold(steps))
}

/// The dock, in its two lanes: the cars that can board, and the cars
/// that are standing there held.
///
/// ONE partition, so the two lanes cannot overlap or leave a gap, and so
/// the depth that fires a train counts boardable cars only — a held car
/// counted at the threshold fires a train it then declines to join,
/// which is the empty-window defect the conductor's own `parked_ready`
/// already excludes it for (f4baea39). Both lanes keep the order the
/// dock read handed them — the station's own order, which is the caller's
/// to decide and not this function's to reinvent.
///
/// TWO THINGS KEEP A CAR ON THE DOCK UNABLE TO BOARD, and both list here:
/// an operator's `hold`, and a dock re-gate whose red still stands
/// ([`crate::dock_red`], backlog 2fccbfd6). Before the second, a car the
/// conductor held for hours on a red re-gate was drawn in the boardable
/// lane and counted toward the depth that fires a train. A hold wins the
/// reason when both are true: it is the brake a person placed, and the
/// red is re-read the pass after it is released.
pub fn dock_lanes(dock_cars: &[(Job, Vec<Step>)]) -> (Vec<DockCar>, Vec<HeldCar>) {
    let mut parked: Vec<DockCar> = Vec::new();
    let mut held: Vec<HeldCar> = Vec::new();
    for (job, steps) in dock_cars {
        // Both, when both stand: lifting the hold leaves the stop.
        let stopped = car_hold_reason(steps)
            .into_iter()
            .chain(car_stop_before_release(job, steps))
            .collect::<Vec<_>>();
        let brake = (!stopped.is_empty())
            .then(|| (stopped.join("; "), CarHoldKind::Operator))
            .or_else(|| {
                crate::dock_red::regate_red(&job.metadata)
                    .map(|r| (r.reason(), CarHoldKind::RegateRed))
            });
        match brake {
            Some((reason, kind)) => held.push(HeldCar {
                car: dock_car(job),
                reason,
                kind,
                release: None,
                owed: None,
                auto_release: car_auto_release(steps),
                folded_into: car_folded_into(steps),
                carrier_spent: None,
                landed_in: None,
            }),
            None => parked.push(dock_car(job)),
        }
    }
    (parked, held)
}

/// Whether a read ANSWERED — which is not the same question as what it
/// answered.
///
/// Three of this block's inputs are read by the handler, and each fails
/// in a shape its own value cannot tell apart from a real answer: a
/// failed `active_rules()` is an empty rule list, a failed
/// `last_firing()` is a `None` firing, an unreadable `loading-dock` row
/// is an empty dock. Collapsed — `unwrap_or_default()`,
/// `.ok().flatten()` — the payload then answers the PERMISSIVE way:
/// nothing is configured, nothing is holding, which are the two answers
/// that let something proceed (31783deb). So the reading travels beside
/// the rows, and every sentence below says "could not be read" where it
/// would otherwise say "is not configured".
///
/// An enum rather than a `bool` because the call site reads as the fact
/// it states; `build_status(.., false)` does not. It rides the wire too
/// (`cadence_reading`, `last_board_reading`), because the nulls it
/// qualifies — `dock_threshold`, `cooldown_minutes`, `last_board_at` —
/// cannot carry the distinction themselves: the same reason the dock's
/// provenance is stated beside the dock lane as `dock_source`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reading {
    /// The value beside this reading IS the answer. An empty list means
    /// empty; a count of zero is a count.
    #[default]
    Read,
    /// The read did not answer — no repository wired, or it failed. The
    /// value beside it carries no information.
    Unread,
    /// The read was not MADE for this caller (backlog d0058c92): its
    /// policy scope does not read every packet, and the record is not
    /// scoped by packet — the board rule's firing names when the track
    /// last boarded, whoever's cars it took. The value beside it carries
    /// no information, as with `Unread`, but it is a refusal by scope,
    /// not a failure, and says so: "could not be read" would be a
    /// failure's words for it (the borders learned that in 493cebf3).
    /// Only the board firing is ever withheld; the dock and the cadence
    /// rows are read within the caller's scope or not at all.
    Withheld,
}

impl Reading {
    /// The reading an `Option` from a read already carries: `Some`
    /// answered, `None` did not.
    ///
    /// The handler collapses each failed read into an `Option` for the
    /// rows themselves, so deriving the reading from that same `Option`
    /// keeps one fact in one place (CLAUDE.md §9a) — a hand-written
    /// `Reading::Read` beside it is a second copy, free to drift.
    ///
    /// NOT for a read whose own answer is an `Option`: a board rule that
    /// has never fired answers `Ok(None)`, and that is `Read`. Those
    /// match on the `Result`.
    pub fn of<T>(read: &Option<T>) -> Self {
        if read.is_some() {
            Self::Read
        } else {
            Self::Unread
        }
    }
}

/// Which of the boarding block's two registry reads answered — the
/// active cadence rows, and the board rule's last firing.
///
/// One value rather than two positional `Reading` arguments: adjacent
/// parameters of the same type compile transposed, which is the whole
/// reason [`YardInputs`] exists.
///
/// `Default` asserts both reads answered. That is the shape for a caller
/// that HOLDS the rows — the unit tests, and the denied reader's empty
/// status — never a default the handler takes: it states each reading
/// from its own read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BoardingReadings {
    /// Whether `active_rules()` answered. `Unread` → the threshold, the
    /// cooldown and the clock times are unknown, not absent.
    pub cadence: Reading,
    /// Whether the board rules' `last_firing()` reads answered — one per
    /// rule that departs a train, see [`BoardFirings`]. `Unread` → no
    /// cooldown can be computed and no last board stated, and "no
    /// cooldown in force" must not be implied by the nulls that stand in
    /// their place.
    pub last_board: Reading,
}

/// The board rules' newest firings, one per rule that departs a train
/// — the facts the boarding block reads from `cadence_firings`.
///
/// Two firings rather than one because the two numbers derived from
/// them belong to DIFFERENT rules, and the block stated them as if they
/// were one (43fb424f). The conductor paces each cadence row on its own
/// firing history (`cadence::last_firing(&rule.name)`), and
/// `cooldown_minutes` lives in the depth row alone — so a clock window
/// boards regardless of the depth rule's cooldown and does not reset it.
/// Measured 2026-09-14: train 33eaad45 boarded at 18:06:11 on the 18:05
/// window and train d078acd2 at 18:22:09 on the depth rule, 16 min apart
/// under a stated "min 45 min between boards", while `last_board_at`
/// (read from the depth rule only) still showed 17:26:57. Both boards
/// were legal; the reading was the defect. Now the last board is the
/// newest of the two, and the cooldown is measured on `depth` alone.
///
/// A struct rather than two adjacent `Option<&LastFiring>` parameters,
/// for the reason [`BoardingReadings`] and [`YardInputs`] give: adjacent
/// parameters of one type compile transposed.
#[derive(Debug, Clone, Copy, Default)]
pub struct BoardFirings<'a> {
    /// The depth rule's newest firing. The cooldown is measured on THIS
    /// and only this.
    pub depth: Option<&'a LastFiring>,
    /// The clock rule's newest firing — a scheduled window's board.
    pub clock: Option<&'a LastFiring>,
}

impl<'a> BoardFirings<'a> {
    /// The newest firing across the board rules — what `last_board_at`
    /// states: when a train last boarded, whichever rule boarded it.
    pub fn newest(self) -> Option<&'a LastFiring> {
        [self.depth, self.clock]
            .into_iter()
            .flatten()
            .max_by_key(|f| f.fired_at)
    }
}

/// The boarding predicate, rendered from the live cadence rows — the
/// answer to "when and why will the next train board?".
///
/// Every number here comes from a `cadence_rules` row, never a constant:
/// the whole point is the page shows what the registry currently says,
/// so a threshold changed by an operator moves this line with it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoardingPredicate {
    /// The parked-car threshold that boards a train (the `queue-depth`
    /// rule's `min_dock_depth`), when one is configured.
    pub dock_threshold: Option<i32>,
    /// The cooldown after a depth-triggered board (`cooldown_minutes`).
    pub cooldown_minutes: Option<i32>,
    /// The times-of-day a train boards (the `clock` rule's `at_times`),
    /// verbatim from the row — e.g. `["06:00","18:00"]`.
    pub at_times: Vec<String>,
    /// How many cars are parked right now — `None` when the dock could
    /// not be READ (no station registry wired, or the row's read failed).
    ///
    /// NOT a zero. A zero here is a count, and a count nobody took is
    /// exactly the shape that passes an absence assertion falsely:
    /// 61085a9e measured that from the reader's side (an unidentified
    /// reader got trains, dock, held, recent and `dock_depth` ALL zero —
    /// a confident, well-formed, completely idle yard), and this is the
    /// same lesson applied to the SERVER's own answer. With the station
    /// row unreadable the payload used to say "I could not read the dock"
    /// and "the dock has nothing in it" at once, and an operator or a
    /// verb acts on the second (efe6ef10).
    pub dock_depth: Option<usize>,
    /// Whether the dock has reached the depth threshold this instant.
    /// `None` when the question has NO ANSWER — either no depth rule is
    /// configured, or the dock depth could not be read. A reader must not
    /// treat `None` as `false`: the TS parser keeps it `null` and
    /// `boardsWhen` branches on it rather than falling through to "below
    /// the threshold".
    pub threshold_met: Option<bool>,
    /// Whether the cadence rows above could be READ. `unread` says the
    /// three nulls-or-empties over it — `dock_threshold`,
    /// `cooldown_minutes`, `at_times` — are values nobody read, not
    /// absences the registry reports. Neither can say that itself, and
    /// the difference is the difference between "nothing boards on dock
    /// depth" and "I cannot tell you what boards a train".
    #[serde(default)]
    pub cadence_reading: Reading,
    /// A plain-language sentence an operator can read without knowing
    /// the rule shapes.
    pub summary: String,
    /// Why it is not boarding RIGHT NOW and what clears it — flattened,
    /// so `held_because` rides the wire beside `threshold_met`.
    #[serde(flatten)]
    pub hold: BoardHold,
}

/// Why the dock is not boarding RIGHT NOW, and what clears it.
///
/// The conductor decides this every tick (`boss-cli` `cadence::decide`:
/// the depth and cooldown guards in `due_window`, then the single-track
/// check) and until now wrote the answer only to its journal. Twice on
/// 2026-09-07 an operator watched a threshold-met dock not board and
/// had to ask why; both times the answer was a cooldown with minutes
/// left. So the read-model re-derives the decision from the same facts
/// the conductor reads — the depth rule, the board rule's last firing,
/// the dock, the open trains — and says it here.
///
/// A SECOND derivation of that decision (CLAUDE.md §9a): the conductor's
/// acts, this one only reports, and the two are pinned together by the
/// unit tests on `boarding_hold` (one per hold, one per release rule,
/// one for precedence) and the HTTP cases in `tests/yard_status_http.rs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoardHold {
    /// The hold in force — `"track occupied (N open train(s))"` (N
    /// counts the open trains still before their merge — a merged train
    /// awaiting deploy or converge holds nothing, see `holds_the_track`),
    /// `"cooldown — M min left"`, or `"below threshold (depth D of T)"`
    /// — or `None` when the dock would board on the conductor's next
    /// tick. When several apply the line names one, in the order the
    /// conductor checks them: track, then cooldown, then depth.
    ///
    /// With none of those in force, the board's OWN last decision, when
    /// its newest firing recorded a refusal (`BoardDecision::refusal`,
    /// backlog 96f02540) — `"held: …"` or `"no boardable car: …"`, the
    /// conductor's journal line verbatim — because the board fires and
    /// refuses on its own grounds (every car held, a conflict, a consist
    /// refusal), and `None` here would say it boards.
    ///
    /// With the dock depth unread and no other hold visible it carries
    /// the admission instead (`"the dock depth could not be read — the
    /// N-car threshold cannot be evaluated"`), because `None` here is
    /// read as a go-ahead and the read-model has no grounds for one.
    ///
    /// Ahead of every other line while a board is running — see
    /// [`Self::board_in_progress`] — `"boarding in progress since HH:MMZ
    /// (no outcome recorded yet)"`.
    pub held_because: Option<String>,
    /// The newest board firing has no recorded outcome, fired within
    /// [`BOARD_IN_PROGRESS_MINUTES`], and no train holds the track yet:
    /// a board assembling its train (backlog 5b392fd4). The firing is
    /// recorded before the train packet exists — measured 2026-09-26,
    /// fired 19:42:02, packet opened 19:43:15 — and for that window the
    /// block used to read as a finished board that produced no train
    /// and spent its cooldown. `held_because` and `next_board` say so in
    /// words; this is the same fact for a reader that branches on it.
    /// It changes no other field: the cooldown minutes stand, because no
    /// outcome still HOLDS the depth rule ([`cooldown_released`]).
    /// Absent on the wire when false, so an older reader sees nothing new.
    #[serde(default, skip_serializing_if = "crate::borders::is_false")]
    pub board_in_progress: bool,
    /// Minutes until the DEPTH rule's board cooldown clears; `None` when
    /// none is running — never fired, elapsed, or released by a firing
    /// that boarded nothing. Measured on the depth rule's own last
    /// firing, never on `last_board_at`: a clock-window board neither
    /// resets it nor waits for it (43fb424f).
    pub cooldown_remaining_minutes: Option<u32>,
    /// The rule whose pacing `cooldown_remaining_minutes` measures — the
    /// depth rule's name, when one with a `cooldown_minutes` is
    /// configured. Stated beside the minutes so the pair above cannot be
    /// read as a property of the track: the last board may be another
    /// rule's.
    #[serde(default)]
    pub cooldown_rule: Option<String>,
    /// When a board rule last fired, released or not — the newest firing
    /// across the rules that depart a train (depth AND clock window), see
    /// [`BoardFirings::newest`]. The track's last board, not one rule's.
    pub last_board_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Whether those firings could be READ. `unread` says `last_board_at`
    /// and `cooldown_remaining_minutes` are nulls nobody read — not "it
    /// has never boarded" and not "no cooldown is running", which is how
    /// the pair reads on its own and is the permissive answer. `withheld`
    /// says the same nulls were never read for THIS caller, whose scope
    /// does not read every packet (backlog d0058c92) — a refusal, not a
    /// failure.
    #[serde(default)]
    pub last_board_reading: Reading,
    /// The sentence. A depth rule has no clock (`next_due` promises it
    /// no window), so this is always "boards on the next tick once …",
    /// naming EVERY hold that has to clear — never a time of day.
    ///
    /// When a clock rule is ALSO configured it carries a trailing "or
    /// sooner at a scheduled clock window" clause, naming the holds that
    /// bind the depth rule only. That rule boards on its own firing
    /// history and never reads `cooldown_minutes` or `min_dock_depth`
    /// (see [`boarding_hold`]), so a sentence that stopped at the depth
    /// answer overstated the wait — 2026-09-10 18:04:47Z it said "once
    /// the cooldown clears (16 min)" and a train boarded 73 seconds
    /// later on the 18:05 window. Still no time of day: the board lands
    /// on the conductor's next TICK after an elapsed window, not at the
    /// window, so an hour here would replace one false promise with
    /// another.
    ///
    /// An unread dock gets the same treatment one step further: it
    /// opens `"cannot say — …"`, names the holds it CAN still read, and
    /// refuses both "boards on the next tick" and "once the dock reaches
    /// N" — neither is derivable without the row. A configured clock rule
    /// is still named, since it never reads the depth at all.
    pub next_board: String,
}

/// The one phrase every sentence in this block uses for an unread dock,
/// so the admission reads the same in the summary, the hold and
/// `next_board` — and so a reader (or a probe) greps for one string
/// rather than three near-identical ones (CLAUDE.md §9a).
pub const DEPTH_UNREAD: &str = "the dock depth could not be read";

/// The same, for the cadence rows — used by the summary, the hold and
/// `next_board`, so the admission reads the same in all three.
pub const CADENCE_UNREAD: &str = "the boarding cadence could not be read";

/// The same, for the board rule's last firing.
pub const FIRING_UNREAD: &str = "the board rule's last firing could not be read";

/// The board rule's last firing, NOT READ for this caller
/// ([`Reading::Withheld`], backlog d0058c92) — the refusal's own words,
/// so a narrowed caller is never told the record failed.
pub const FIRING_WITHHELD: &str = "the board rule's last firing is withheld from this caller, \
                                   whose policy scope does not read every packet";

/// A cadence rule fires by DEPTH when it declares `min_dock_depth`.
/// Public so the handler reads the board rule's last firing under the
/// same row the predicate reads the threshold from.
pub fn depth_rule(rules: &[CadenceRuleRow]) -> Option<&CadenceRuleRow> {
    rules.iter().find(|r| r.min_dock_depth.is_some())
}

/// A cadence rule fires by CLOCK when it declares `at_times` (and is not
/// the calendar basis, which also uses `at_times` but for whole days).
/// Public for the same reason [`depth_rule`] is: the handler reads this
/// rule's last firing under the row the predicate reads `at_times` from.
pub fn clock_rule(rules: &[CadenceRuleRow]) -> Option<&CadenceRuleRow> {
    // A clock row is a BOARDING trigger only if its verb departs a train
    // — the conductor's own rule, read from its one home (634a475b).
    rules.iter().find(|r| {
        r.basis == "clock" && r.at_times.is_some() && crate::cadence::departs_a_train(&r.verb)
    })
}

/// The `at_times` array as a list of `HH:MM` strings, dropping anything
/// that is not a string — a malformed row degrades to fewer times, never
/// a panic.
fn at_times_of(rule: Option<&CadenceRuleRow>) -> Vec<String> {
    rule.and_then(|r| r.at_times.as_ref())
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// `on_track` is the number of open trains still before their merge —
/// the ones that hold the track (`holds_the_track`).
///
/// `dock_depth` is a READING, not a number: `None` means the dock could
/// not be read, and every sentence below then says so instead of
/// answering with a zero — the same posture `now: None` already takes
/// ("no clock, no claim").
///
/// `readings` says which of the two registry reads behind `rules` and
/// `firings` ANSWERED — see [`BoardingReadings`]. It rides last, the
/// qualifier on everything before it, the same position it takes on
/// [`build_status_for`].
pub fn boarding_predicate(
    rules: &[CadenceRuleRow],
    dock_depth: Option<usize>,
    firings: BoardFirings<'_>,
    on_track: usize,
    now: Option<chrono::DateTime<chrono::Utc>>,
    readings: BoardingReadings,
) -> BoardingPredicate {
    let depth = depth_rule(rules);
    let dock_threshold = depth.and_then(|r| r.min_dock_depth);
    let cooldown_minutes = depth.and_then(|r| r.cooldown_minutes);
    let at_times = at_times_of(clock_rule(rules));
    // Both halves have to be present for the question to have an answer:
    // a threshold with no depth behind it is not "not met".
    let threshold_met = dock_threshold
        .zip(dock_depth)
        .map(|(t, d)| d as i64 >= i64::from(t));

    let mut clauses: Vec<String> = Vec::new();
    if let Some(t) = dock_threshold {
        let mut c = format!("{t} parked cars");
        // WHOSE minimum: the depth rule's, not the track's. "between
        // boards" read as a spacing every train keeps, and a clock window
        // boards through it (43fb424f: two trains 16 min apart under a
        // stated 45). `cooldown_rule` carries the row's name.
        if let Some(cd) = cooldown_minutes {
            c.push_str(&format!(" (min {cd} min between depth-rule boards)"));
        }
        clauses.push(c);
    }
    if !at_times.is_empty() {
        clauses.push(format!("{} UTC", at_times.join(" / ")));
    }
    // The depth as a sentence. An unread dock states the absence; it
    // never borrows a zero to fill the slot.
    let parked = match dock_depth {
        Some(d) => format!("{d} car(s) parked now"),
        None => DEPTH_UNREAD.to_string(),
    };
    let summary = if readings.cadence == Reading::Unread {
        // The rows did not answer, so there is no cadence to state. This
        // used to fall into the branch below and say "No boarding cadence
        // is configured" — a claim about the registry, from a process
        // that could not read it (31783deb). The dock's own reading still
        // stands: one failed read must not silence the ones that
        // answered.
        format!("Cannot say when a train boards — {CADENCE_UNREAD}; {parked}.")
    } else if clauses.is_empty() {
        // The rows were READ and hold no cadence — say so plainly rather
        // than imply a schedule the registry does not hold.
        format!(
            "No boarding cadence is configured; {parked}. \
             The conductor boards on its own schedule."
        )
    } else {
        let met = match (dock_threshold, threshold_met) {
            (_, Some(true)) => " — the dock threshold is met",
            (_, Some(false)) => " — below the dock threshold",
            // A threshold IS configured and the depth is unread: the
            // question stands and has no answer. Saying nothing here
            // would read as "the threshold does not apply".
            (Some(_), None) => " — so the threshold cannot be evaluated",
            (None, None) => "",
        };
        format!("Boards at {}; {parked}{met}.", clauses.join(" or "))
    };

    BoardingPredicate {
        dock_threshold,
        cooldown_minutes,
        at_times,
        dock_depth,
        threshold_met,
        cadence_reading: readings.cadence,
        summary,
        hold: boarding_hold(rules, firings, dock_depth, on_track, now, readings),
    }
}

/// The conductor's cooldown-release rule, verbatim from `due_window`: a
/// firing that boarded nothing — failed (`rc != 0`) or idle (the loop
/// records that as a non-zero `IDLE_BOARD_RC`) — releases the window
/// early. No recorded outcome (`rc == None`) is still in flight and
/// HOLDS, since re-firing under it would double-board.
fn cooldown_released(last: &LastFiring) -> bool {
    last.rc.is_some_and(|rc| rc != 0)
}

/// How long a board firing with no recorded outcome reads as a board
/// still running ([`BoardHold::board_in_progress`], backlog 5b392fd4).
///
/// No outcome means in flight OR cut off, and the read-model cannot see
/// the conductor's process to tell the two apart. A board runs for its
/// lock wait (60 s, `REFRESH_LOCK_WAIT`) plus assembly and the consist
/// check: 73 s measured 2026-09-26, "two or three minutes" in a940e83b.
/// The cut-off claim is the common other case — the landing's converge
/// rolls the conductor mid-board, and the claim keeps `rc: null` until
/// the next firing, which on a shallow dock may be hours. So past this
/// ceiling the firing is not called a board in progress, and the block
/// says only the cooldown it holds, as it did before. Generous over the
/// measured run on purpose: an over-long "in progress" is a minute of
/// optimism, while saying it for a dead claim would be the same false
/// reading this field exists to remove, pointed the other way.
pub const BOARD_IN_PROGRESS_MINUTES: i64 = 15;

/// The newest board firing, when it reads as a board still running —
/// see [`BOARD_IN_PROGRESS_MINUTES`]. `None` whenever any input it rests
/// on is missing: an unread record, no clock, or a train already on the
/// track (whose own hold then names it).
fn board_in_progress<'a>(
    firings: BoardFirings<'a>,
    on_track: usize,
    now: Option<chrono::DateTime<chrono::Utc>>,
    readings: BoardingReadings,
) -> Option<&'a LastFiring> {
    let now = now?;
    (readings.cadence == Reading::Read && readings.last_board == Reading::Read && on_track == 0)
        .then(|| firings.newest())
        .flatten()
        .filter(|f| f.rc.is_none())
        .filter(|f| now - f.fired_at < chrono::Duration::minutes(BOARD_IN_PROGRESS_MINUTES))
}

/// The boarding decision for the queue-depth rule, as the conductor
/// would make it on its next tick — see [`BoardHold`].
///
/// Pure: (rules, the board rules' last firings, dock depth, trains on
/// the track — open and still before their merge, see `holds_the_track`
/// — now) in, the hold out. The cooldown needs a clock: no clock, no
/// cooldown reading — the rule `build_status` keeps for stalls. Only the
/// clockless empty status takes that path, and it carries no firing.
///
/// `held_because` and `cooldown_remaining_minutes` are the queue-depth
/// rule's answer and only its. `next_board` and `last_board_at` are not:
/// the first answers "when does the next train board?", the second "when
/// did one last board?", and a CLOCK rule boards too. The conductor
/// evaluates each cadence row against its own last firing
/// (`cadence::last_firing(&rule.name)`), and `cooldown_minutes` /
/// `min_dock_depth` live inside `Basis::QueueDepth` — `due_window` reads
/// them in that arm alone. So the cooldown and the depth threshold hold
/// the depth rule and nothing else, while the open-train count holds
/// every departing verb. `next_board` says which of its holds the clock
/// rule is exempt from, because a reader who acts on the sentence is
/// otherwise told to wait for a board that already happened; the
/// cooldown is computed from `firings.depth` alone and `last_board_at`
/// from the newest of both, because the pair used to be read from the
/// depth rule together and a clock board never appeared (43fb424f).
pub fn boarding_hold(
    rules: &[CadenceRuleRow],
    firings: BoardFirings<'_>,
    dock_depth: Option<usize>,
    on_track: usize,
    now: Option<chrono::DateTime<chrono::Utc>>,
    readings: BoardingReadings,
) -> BoardHold {
    let depth = depth_rule(rules);
    let threshold = depth.and_then(|r| r.min_dock_depth);
    // The rule the cooldown paces, named whenever one declares a
    // cooldown — in force or not, so the field reads the same across
    // the arms below.
    let cooldown_rule = depth
        .filter(|r| r.cooldown_minutes.is_some())
        .map(|r| r.name.clone());
    // The newest board of ANY rule: the track's last board.
    let last_board_at = firings.newest().map(|l| l.fired_at);
    // The DEPTH rule's own firing paces the depth rule's cooldown.
    let cooldown_remaining = firings
        .depth
        .filter(|l| !cooldown_released(l))
        .zip(now)
        .zip(depth.and_then(|r| r.cooldown_minutes).filter(|cd| *cd > 0))
        .and_then(|((last, now), cd)| {
            let elapsed = now - last.fired_at;
            (elapsed < chrono::Duration::minutes(i64::from(cd)))
                .then(|| i64::from(cd) - elapsed.num_minutes())
                // Held means at least a minute left; a firing stamped in
                // the future (clock skew) reads as the whole cooldown.
                .and_then(|left| u32::try_from(left.clamp(1, i64::from(cd))).ok())
        });

    // The track hold, built before the branches so both the unread
    // arm and the main one name it with ONE copy of the sentence. It is
    // readable whatever the registry reads did: it comes from the open
    // train list, and that read returns 500 rather than an empty board.
    //
    // `decide` checks the open-train count for every verb that departs a
    // train, before it claims a window — so it is never an exemption
    // (the `None` third element).
    let track_hold = (on_track > 0).then(|| {
        let s = if on_track == 1 { "" } else { "s" };
        (
            format!("track occupied ({on_track} open train{s})"),
            "the track clears".to_string(),
            None,
        )
    });
    // "held by A and B, and " — the prefix a "cannot say" sentence wears
    // when it can still read some holds.
    let held_by = |holds: &[(String, String, Option<&'static str>)]| {
        if holds.is_empty() {
            String::new()
        } else {
            format!(
                "held by {}, and ",
                holds
                    .iter()
                    .map(|(why, _, _)| why.as_str())
                    .collect::<Vec<_>>()
                    .join(" and ")
            )
        }
    };

    // The rows did not answer, so NOTHING rule-shaped below is derivable:
    // no threshold, no cooldown, no clock window — and whether a clock
    // rule even exists is itself unknown, so none is claimed. Until the
    // reading existed this was indistinguishable from the "no depth rule
    // is configured" directly below, which is a different claim and, on a
    // deployment that has a depth rule, false (31783deb).
    if readings.cadence == Reading::Unread {
        let holds: Vec<_> = track_hold.into_iter().collect();
        let admission = format!("{CADENCE_UNREAD}, so no boarding rule can be evaluated");
        return BoardHold {
            // The hold the read-model can still see, first — the
            // conductor's own order — and the admission when it sees
            // none, because `None` here reads as a go-ahead.
            held_because: Some(
                holds
                    .first()
                    .map_or_else(|| admission.clone(), |(why, _, _)| why.clone()),
            ),
            board_in_progress: false,
            cooldown_remaining_minutes: None,
            cooldown_rule: cooldown_rule.clone(),
            last_board_at,
            last_board_reading: readings.last_board,
            next_board: format!("cannot say — {}{admission}", held_by(&holds)),
        };
    }

    // A board running now comes first (5b392fd4): the firing is recorded
    // before its train exists, so the track hold cannot name it yet and
    // the cooldown it started would read as a board that left nothing.
    // Only the sentence changes — the cooldown minutes are the same
    // number the arms below would serve, since no outcome still holds.
    if let Some(running) = board_in_progress(firings, on_track, now, readings) {
        return BoardHold {
            held_because: Some(format!(
                "boarding in progress since {} (no outcome recorded yet)",
                running.fired_at.format("%H:%MZ")
            )),
            board_in_progress: true,
            cooldown_remaining_minutes: cooldown_remaining,
            cooldown_rule,
            last_board_at,
            last_board_reading: readings.last_board,
            next_board: "when the board in progress records its outcome".to_string(),
        };
    }

    // The rows WERE read and hold no depth rule → nothing boards on dock
    // depth, so no cooldown and no threshold apply. But "no depth rule"
    // is NOT "nothing holds" (382d3383): an open train holds the track
    // for EVERY departing verb, the clock board included, and a clock
    // rule that exists still boards at its window. Both are facts the
    // rows did not create, so both are stated; only the depth trigger is
    // absent. Pinned by no_depth_rule_says_so_rather_than_inventing_a_hold
    // (no train, no invented hold) and no_depth_rule_with_a_train_on_the_
    // track_still_names_the_track_hold.
    if threshold.is_none() {
        let holds: Vec<_> = track_hold.into_iter().collect();
        let clock = match (clock_rule(rules), holds.is_empty()) {
            (Some(_), true) => " — a scheduled clock window still boards",
            (Some(_), false) => " — a scheduled clock window boards once the track clears",
            (None, _) => "",
        };
        return BoardHold {
            held_because: holds.first().map(|(why, _, _)| why.clone()),
            board_in_progress: false,
            cooldown_remaining_minutes: None,
            cooldown_rule: cooldown_rule.clone(),
            last_board_at,
            last_board_reading: readings.last_board,
            next_board: format!(
                "no depth rule is configured — nothing boards on dock depth{clock}{}",
                if holds.is_empty() {
                    String::new()
                } else {
                    format!("; {}", held_by(&holds).trim_end_matches(", and "))
                }
            ),
        };
    }
    // (why it holds, what clears it, what a clock rule is exempt from)
    // — in the conductor's order. The third element is `Some(name)` when
    // the hold binds the DEPTH rule ONLY, so a configured clock rule
    // boards straight through it; `None` means it binds every departing
    // verb and the clock rule waits too.
    let mut holds: Vec<(String, String, Option<&'static str>)> = Vec::new();
    holds.extend(track_hold);
    if let Some(m) = cooldown_remaining {
        holds.push((
            format!("cooldown — {m} min left"),
            format!("the cooldown clears ({m} min)"),
            Some("the cooldown"),
        ));
    }
    if let Some(t) = threshold
        && let Some(d) = dock_depth
        && (d as i64) < i64::from(t)
    {
        holds.push((
            format!("below threshold (depth {d} of {t})"),
            format!("the dock reaches {t}"),
            Some("the dock threshold"),
        ));
    }
    // What cannot be decided either way, in the conductor's own order
    // (cooldown before depth). The holds above are read from facts these
    // admissions owe nothing to — the track from the open trains, the
    // depth from the dock row — so they stand and are named first; these
    // say what the read-model could not reach.
    //
    // Each entry is (the `next_board` clause, the `held_because` line,
    // what a clock rule is exempt from) — the same three parts a hold
    // carries, because the sentences treat them the same way.
    let mut admissions: Vec<(String, String, &'static str)> = Vec::new();
    // A cooldown term with no firing behind it: the firing read failed,
    // so the three nulls it leaves must not read as "no cooldown in
    // force" (31783deb). Or it was withheld from this caller (d0058c92):
    // the same three nulls, the same refusal to imply a go-ahead, and the
    // refusal's own words rather than a failure's.
    let firing_admission = match readings.last_board {
        Reading::Read => None,
        Reading::Unread => Some(FIRING_UNREAD),
        Reading::Withheld => Some(FIRING_WITHHELD),
    };
    if let Some(why) = firing_admission {
        admissions.push((
            format!("{why}, so the cooldown cannot be evaluated"),
            format!("{why} — the cooldown cannot be evaluated"),
            "the cooldown",
        ));
    }
    // A depth term with no depth behind it. `threshold` is `Some` here by
    // construction.
    if let Some(t) = threshold.filter(|_| dock_depth.is_none()) {
        admissions.push((
            format!("{DEPTH_UNREAD}, so the {t}-car threshold cannot be evaluated"),
            format!("{DEPTH_UNREAD} — the {t}-car threshold cannot be evaluated"),
            "the dock depth",
        ));
    }

    // THE BOARD'S OWN LAST WORD (backlog 96f02540). The holds above are
    // the cadence loop's — they decide whether the board FIRES. Once it
    // fires, the board decides for itself, and every tick records that
    // decision on its firing (`board_decision::BoardDecision`). With no
    // cadence hold in force, the newest board firing's decision is what
    // holds the dock, stated in the board's own words: from 02:42Z to past
    // 03:15Z on 2026-09-28 the board refused every tick with seven cars
    // parked while this block, knowing only the track, the cooldown and
    // the depth, told `boss orient` "nothing holds it". A firing with no
    // outcome yet, or one that departed a train, states nothing here.
    let refused = (holds.is_empty() && admissions.is_empty())
        .then(|| firings.newest())
        .flatten()
        .and_then(|last| {
            last.board_decision
                .as_ref()
                .and_then(crate::board_decision::BoardDecision::refusal)
                .map(|why| (last.fired_at, why))
        });

    let next_board = if !admissions.is_empty() {
        // Never "boards on the next tick", never "once the dock reaches
        // N": without the rows neither is a sentence this read-model can
        // stand behind. Same refusal as the clock clause below
        // (44576594) — name what must clear, promise no instant.
        //
        // A clock rule reads neither `min_dock_depth` nor
        // `cooldown_minutes`, so it boards through both admissions
        // untouched — and a sentence that stopped at "cannot say" would
        // hide a board that IS scheduled. Still a window, never an hour.
        let clock = if clock_rule(rules).is_some() {
            format!(
                " — a scheduled clock window boards regardless of {}",
                admissions
                    .iter()
                    .map(|(_, _, exempt)| *exempt)
                    .collect::<Vec<_>>()
                    .join(" or ")
            )
        } else {
            String::new()
        };
        format!(
            "cannot say — {}{}{clock}",
            held_by(&holds),
            admissions
                .iter()
                .map(|(clause, _, _)| clause.as_str())
                .collect::<Vec<_>>()
                .join(" and ")
        )
    } else if let Some((at, why)) = &refused {
        format!(
            "the board refused on its last tick ({}) — {why}; the conductor asks again on its \
             next tick",
            at.format("%H:%MZ")
        )
    } else if holds.is_empty() {
        "boards on the next tick".to_string()
    } else {
        {
            let base = format!(
                "boards on the next tick once {}",
                holds
                    .iter()
                    .map(|(_, clears, _)| clears.as_str())
                    .collect::<Vec<_>>()
                    .join(" and ")
            );
            // A depth-only hold does not bind a configured clock rule, so
            // stopping at `base` would state a wait the system does not
            // keep — see [`BoardHold::next_board`]. The clock window is
            // named as a window, never as an hour: `at_times` holds
            // `HH:MM`, and the board lands on the next tick after the
            // window, not at it.
            let exempt: Vec<&str> = holds.iter().filter_map(|(_, _, e)| *e).collect();
            match (clock_rule(rules), exempt.as_slice()) {
                (Some(_), [one]) => {
                    format!(
                        "{base} — or sooner at a scheduled clock window, which {one} does not hold"
                    )
                }
                (Some(_), many) if !many.is_empty() => format!(
                    "{base} — or sooner at a scheduled clock window, which neither {} holds",
                    many.join(" nor ")
                ),
                _ => base,
            }
        }
    };
    BoardHold {
        // The hold the read-model can still see, first — and when it can
        // see none and a read came back empty-handed, the ADMISSION
        // rather than `None`. `None` in this slot means "the dock would
        // board on the conductor's next tick" (see the field), and that
        // is a claim nobody can make without the rows: the choice is
        // between a line that might overstate a hold and a `None` that
        // reads as a go-ahead, and this block's posture is to state the
        // absence.
        held_because: holds
            .into_iter()
            .next()
            .map(|(why, _, _)| why)
            .or_else(|| refused.map(|(_, why)| why))
            .or_else(|| admissions.first().map(|(_, line, _)| line.clone())),
        board_in_progress: false,
        cooldown_remaining_minutes: cooldown_remaining,
        cooldown_rule,
        last_board_at,
        last_board_reading: readings.last_board,
        next_board,
    }
}

/// A recently-closed train and its outcome.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecentTrain {
    pub id: String,
    pub title: String,
    /// `arrived` / `cancelled` / `unknown` — from the terminal that
    /// completed (or `metadata.outcome`).
    pub outcome: String,
    /// Boarding → terminal, in seconds: the `collect` stamp to the
    /// instant the train arrived or was cancelled (see
    /// [`journey_seconds`]). `None` when either instant is missing —
    /// never estimated.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub journey_seconds: Option<i64>,
}

/// The outcome of a closed train: the arrived terminal completed →
/// `arrived`; the cancelled terminal completed or `metadata.outcome`
/// says so → `cancelled`; otherwise `unknown`. Never a guess.
fn outcome_of(job: &Job, steps: &[Step]) -> String {
    if is_done(find_step(steps, &ARRIVED)) {
        return "arrived".to_string();
    }
    if let Some(o) = meta_str(&job.metadata, "outcome") {
        return o.to_string();
    }
    "unknown".to_string()
}

/// The instant a closed train reached its terminal. The terminal step's
/// own `completed_at` when some hand stamped one (`arrived`, else
/// `cancelled`); otherwise the job's `metadata.closed_at`, which is
/// where the server records the instant a declared terminal step
/// completed (`close_job_on_terminal`, http/steps.rs — the same `now`
/// that completed the step).
///
/// WHY THE FALLBACK. `arrived` is an OUTCOME step: the server's terminal
/// machinery completes it, not the conductor's `complete_step`, and only
/// the conductor stamps `completed_at`. Measured 2026-09-08 on every
/// closed train the board had ever shown: `collect` stamped, `arrived`
/// completed and bare, `closed_at` on the job — so a journey that
/// demanded the step stamp read `null` on all of them. The instant was
/// in the record the whole time, one level up.
fn terminal_instant(job: &Job, steps: &[Step]) -> Option<chrono::DateTime<chrono::Utc>> {
    let stamped = [ARRIVED, CANCELLED]
        .iter()
        .map(|key| find_step(steps, key))
        .filter(|s| is_done(*s))
        .find_map(completed_at);
    stamped
        .or_else(|| meta_str(&job.metadata, "closed_at"))
        .and_then(parse_instant)
}

/// Boarding → terminal, in seconds. Both ends are read, never
/// estimated: no boarding stamp (a train cancelled before it collected)
/// or no terminal instant (a train still open, or closed by a path that
/// stamped nothing) is `None`.
fn journey_seconds(job: &Job, steps: &[Step]) -> Option<i64> {
    let boarded = boarded_at(steps).and_then(parse_instant)?;
    let terminal = terminal_instant(job, steps)?;
    Some((terminal - boarded).num_seconds())
}

pub fn recent_train(job: &Job, steps: &[Step]) -> RecentTrain {
    RecentTrain {
        id: job.id.to_string(),
        title: job.title.clone(),
        outcome: outcome_of(job, steps),
        journey_seconds: journey_seconds(job, steps),
    }
}

/// How many measurable arrivals the ETA needs before it will publish a
/// number. Ten, because ten is the smallest population where the three
/// order statistics the field publishes are three DISTINCT observations
/// and the low one is not simply the minimum: at n=10 the indices are
/// p10→1, median→5, p90→9. Below that the "spread" would be the range
/// restated, and one wedged 25-hour arrival (the record holds a 90,204s
/// one) could carry the median on its own — it takes six of them to move
/// a median of ten. Measured 2026-09-10 the population is 143 / 105, so
/// the floor costs nothing at normal volume; it binds exactly where it
/// should, on a fresh deployment or after a rebuild, and then the field
/// says what it is short of instead of inventing a number.
pub const MIN_ETA_ARRIVALS: usize = 10;

/// What one arrived train measured, in seconds. The two legs a train
/// actually spends its time on, read from the arrival report the
/// conductor wrote and the `closed_at` the server stamped.
///
/// WHY NOT `total_s`. The arrival report declares `total_s` and
/// `arrived_at`, and both are NULL on every arrived train in the record
/// (measured 2026-09-10: 0 of 143). A reader leaning on them measures
/// nothing while looking like it measured everything, so the legs are
/// derived from the instants that are actually there.
///
/// WHY NOT `merge_to_deploy_s`. It is 0 on every arrival measured — the
/// deploy stamp and the merge stamp are the same instant — so it
/// describes a leg that takes no time while the merge→ARRIVAL leg takes
/// a median of 1,183s, half the journey. Measuring the declared leg
/// would under-state a merged train's remaining time by that half.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ArrivedLegs {
    board_to_merge_s: Option<i64>,
    merge_to_arrival_s: Option<i64>,
}

/// One leg's measured distribution: the median and the 10th/90th
/// percentiles, so a surface can publish a spread instead of a point
/// estimate. The spread is the finding, not decoration — within a single
/// car count, arrivals ranged 770s to 4,274s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegSample {
    /// The 10th percentile — a fast-but-real arrival, never the minimum.
    pub low: i64,
    pub median: i64,
    /// The 90th percentile. Deliberately NOT the maximum: the record
    /// holds a 25-hour wedged train, and one of those is not a forecast.
    pub high: i64,
    /// How many arrivals this leg was measured from.
    pub n: usize,
}

/// What the arrived population measured — computed ONCE per status build
/// and shared by every in-flight train, so the sort happens once and
/// every train on the board is measured against the same history.
///
/// `Thin` carries the counts it found rather than a bare `None`: "9
/// arrived trains, 10 needed" sends nobody to re-derive why there is no
/// number (CLAUDE.md §Diagnosis — a verdict must name what failed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EtaBasis {
    Measured {
        board_to_merge: LegSample,
        merge_to_arrival: LegSample,
    },
    Thin {
        /// Trains in the window whose outcome is `arrived`.
        arrivals: usize,
        /// Of those, how many measured at least one leg.
        measurable: usize,
    },
}

/// One arrived train's legs — `None` for anything that did not ARRIVE.
///
/// THE FILTER LIVES HERE, not in the caller, and that is deliberate. A
/// board the consist check refuses still opens a pr-train Job and
/// cancels it, so the recent population is overwhelmingly zero-length
/// cancellations: measured 2026-09-10, 696 of 1,014 pr-trains are
/// `cancelled`, and of the 40 most recent — the window the departure
/// board fetches — exactly ONE had arrived. A population sampled on
/// recency would therefore average a pile of zeros and report a
/// confident, wrong, near-instant ETA. Making the outcome test part of
/// the extractor means a caller cannot forget it.
fn arrived_legs(job: &Job) -> Option<ArrivedLegs> {
    if meta_str(&job.metadata, "outcome") != Some("arrived") {
        return None;
    }
    let timings = job.metadata.get("arrival_report")?.get("timings")?;
    let board_to_merge_s = timings
        .get("board_to_merge_s")
        .and_then(Value::as_i64)
        .filter(|s| *s > 0);
    // The merge→arrival leg: the merge stamp in the report to the
    // `closed_at` the server wrote when the terminal step completed.
    // Both ends are read; a leg that runs backwards (clock skew, or a
    // `closed_at` from another path) is dropped rather than negated.
    let merge_to_arrival_s = meta_str(timings, "merged_at")
        .and_then(parse_instant)
        .zip(meta_str(&job.metadata, "closed_at").and_then(parse_instant))
        .map(|(merged, closed)| (closed - merged).num_seconds())
        .filter(|s| *s > 0);
    (board_to_merge_s.is_some() || merge_to_arrival_s.is_some()).then_some(ArrivedLegs {
        board_to_merge_s,
        merge_to_arrival_s,
    })
}

/// The order statistic at `fraction` of a sorted sample. Index by
/// truncation, clamped inside the slice — the same "an observation, not
/// an interpolation" convention [`typical_gate_seconds`] uses, so the
/// numbers on this page are all read off real arrivals.
fn quantile(sorted: &[i64], fraction: f64) -> Option<i64> {
    if sorted.is_empty() {
        return None;
    }
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    let i = (sorted.len() as f64 * fraction) as usize;
    sorted.get(i.min(sorted.len() - 1)).copied()
}

/// One leg's distribution, or `None` when the leg has no samples. The
/// MIN_ETA_ARRIVALS floor is applied to the POPULATION in [`eta_basis`],
/// not per leg: the two legs have different counts (143 and 105 on the
/// record, because `closed_at` is missing on some arrivals) and the
/// binding constraint belongs in one place.
fn leg_sample(mut v: Vec<i64>) -> Option<LegSample> {
    if v.is_empty() {
        return None;
    }
    v.sort_unstable();
    Some(LegSample {
        low: quantile(&v, 0.10)?,
        median: quantile(&v, 0.50)?,
        high: quantile(&v, 0.90)?,
        n: v.len(),
    })
}

/// What the arrived population measured. Pure: a slice of Jobs in, a
/// distribution or a stated shortfall out.
///
/// CAR COUNT IS NOT A DIMENSION, and the reason is measured rather than
/// assumed. Over 143 arrivals the Spearman rank correlation between car
/// count and board→merge time is 0.167, and the bucket medians are
/// 1,140 / 1,197 / 1,256 / 1,259s for 1 / 2-3 / 4-6 / 7+ cars — a 10%
/// spread BETWEEN buckets against a 770..4,274s spread INSIDE a single
/// one. Slicing the population by car count would cut 143 samples into
/// an 8-sample bucket to move the median by 4%: strictly less
/// information, published with more confidence. So every train is
/// measured against the whole arrived population, and the spread — which
/// is where the real variation lives — is published beside the median.
pub fn eta_basis(arrived: &[Job]) -> EtaBasis {
    let arrivals = arrived
        .iter()
        .filter(|j| meta_str(&j.metadata, "outcome") == Some("arrived"))
        .count();
    let legs: Vec<ArrivedLegs> = arrived.iter().filter_map(arrived_legs).collect();
    let pick =
        |f: fn(&ArrivedLegs) -> Option<i64>| -> Vec<i64> { legs.iter().filter_map(f).collect() };
    let thin = EtaBasis::Thin {
        arrivals,
        measurable: legs.len(),
    };
    if legs.len() < MIN_ETA_ARRIVALS {
        return thin;
    }
    match (
        leg_sample(pick(|l| l.board_to_merge_s)),
        leg_sample(pick(|l| l.merge_to_arrival_s)),
    ) {
        (Some(board_to_merge), Some(merge_to_arrival)) => EtaBasis::Measured {
            board_to_merge,
            merge_to_arrival,
        },
        // One leg measured and the other not is not half an estimate: a
        // whole-journey figure built from one leg would under-state by
        // the other, which is the mixing this type exists to prevent.
        _ => thin,
    }
}

/// When a train in flight is expected to arrive — or why that cannot be
/// said. A tagged union rather than a nullable number, so a reader gets
/// either a figure or a reason and never a bare `null` to interpret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum TrainEta {
    Estimate {
        /// WHICH LEG the figure covers, in words: `boarding → arrival`
        /// for a train not yet merged, `merge → arrival` for one past
        /// it. On the wire because the two are materially different
        /// lengths (a median of 2,389s against 1,183s) and a reader who
        /// has to guess which one they are looking at has no estimate.
        leg: String,
        /// Seconds still to run, measured from this train's own elapsed
        /// time against the population's median. Never negative: a leg
        /// already over-spent contributes nothing, and `overdue` says so.
        remaining_seconds: i64,
        /// The same arithmetic on the population's 10th and 90th
        /// percentiles — the spread, published because one number would
        /// over-claim. Measured spread for a freshly boarded train:
        /// ~35 min typical, 20 to 103 min.
        remaining_low_seconds: i64,
        remaining_high_seconds: i64,
        /// How many arrivals the figure rests on — the binding leg's
        /// count, so it is the smaller of the two when they differ.
        sample_size: usize,
        /// The population and the legs, in words, so the number arrives
        /// with its provenance attached.
        basis: String,
        /// Elapsed has already passed the 90th percentile of everything
        /// measured: this train is outside the whole measured range, and
        /// the surface must look troubled rather than keep counting down
        /// (CLAUDE.md §Diagnosis — "a troubled packet must look
        /// troubled").
        overdue: bool,
    },
    /// No estimate, and why — a thin population, an arrived train, a
    /// missing stamp, or no clock. Never a number.
    Unknown { reason: String },
}

impl Default for TrainEta {
    fn default() -> Self {
        TrainEta::Unknown {
            reason: "no estimate was computed".to_string(),
        }
    }
}

/// The estimate for one train in flight. Pure: its steps, what the
/// arrived population measured, and a clock.
///
/// PHASE-AWARE, because the two legs are the same size. A train that has
/// not merged is estimated across BOTH legs from its boarding stamp; one
/// that has merged is estimated across the remaining leg only, from its
/// MERGE stamp. Telling a merged train the whole-journey figure would
/// roughly double what it has left.
///
/// Every refusal is explicit. A missing stamp is never filled in from
/// the other leg's stamp — that would silently mix the legs, which is the
/// one thing a figure like this must not do.
pub fn train_eta(
    steps: &[Step],
    basis: &EtaBasis,
    now: Option<chrono::DateTime<chrono::Utc>>,
) -> TrainEta {
    let unknown = |reason: String| TrainEta::Unknown { reason };
    let phase = phase_of(steps);
    if phase == TrainPhase::Arrived {
        return unknown("the train has arrived — nothing left to estimate".to_string());
    }
    let EtaBasis::Measured {
        board_to_merge,
        merge_to_arrival,
    } = basis
    else {
        let EtaBasis::Thin {
            arrivals,
            measurable,
        } = basis
        else {
            // Unreachable: `EtaBasis` has two variants and the first was
            // just matched. Written as a statement rather than an
            // `unreachable!()` because library code does not panic.
            return unknown("the arrival history could not be read".to_string());
        };
        return unknown(format!(
            "too little history to measure — {arrivals} arrived train(s) in the window, \
             {measurable} with a readable leg, {MIN_ETA_ARRIVALS} needed"
        ));
    };
    let Some(now) = now else {
        return unknown(
            "no clock — this read-model never reaches for wall time, so elapsed \
             cannot be measured"
                .to_string(),
        );
    };
    // Post-merge: only the remaining leg, measured from the merge.
    let post_merge = matches!(phase, TrainPhase::Deploying | TrainPhase::Converging);
    let (leg, from, legs): (&str, Option<&str>, Vec<&LegSample>) = if post_merge {
        (
            "merge → arrival",
            completed_at(find_step(steps, &MERGED)),
            vec![merge_to_arrival],
        )
    } else {
        (
            "boarding → arrival",
            boarded_at(steps),
            vec![board_to_merge, merge_to_arrival],
        )
    };
    let Some(started) = from.and_then(parse_instant) else {
        return unknown(format!(
            "no {} stamp on this train — elapsed time is unreadable, and an \
             estimate from the other leg's stamp would mix the legs",
            if post_merge { "merge" } else { "boarding" }
        ));
    };
    let elapsed = (now - started).num_seconds().max(0);
    // The leg under way is spent down by the elapsed time; every leg
    // after it is still whole. `legs[0]` is always the one under way.
    let project = |pick: fn(&LegSample) -> i64| -> i64 {
        legs.iter()
            .enumerate()
            .map(|(i, s)| {
                let v = pick(s);
                if i == 0 { (v - elapsed).max(0) } else { v }
            })
            .sum()
    };
    let high = legs.iter().map(|s| s.high).sum::<i64>();
    TrainEta::Estimate {
        leg: leg.to_string(),
        remaining_seconds: project(|s| s.median),
        remaining_low_seconds: project(|s| s.low),
        remaining_high_seconds: project(|s| s.high),
        sample_size: legs.iter().map(|s| s.n).min().unwrap_or(0),
        basis: if post_merge {
            format!(
                "median of {} measured merge→arrival legs (10th–90th: {}–{}s)",
                merge_to_arrival.n, merge_to_arrival.low, merge_to_arrival.high
            )
        } else {
            format!(
                "median of recent arrivals — boarding→merge from {}, merge→arrival from {}",
                board_to_merge.n, merge_to_arrival.n
            )
        },
        overdue: elapsed > high,
    }
}

/// The alarm thresholds the yard runs on, surfaced from the delivery
/// policy so the page names the same numbers the conductor enforces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyThresholds {
    pub stall_hours: Option<i32>,
    pub max_red_trains: Option<i32>,
    /// Held cars at or over which a review owed on a car outranks urgent
    /// builds at `boss dispatch`'s urgent-first door (backlog 544984e5).
    /// Served here, beside `held_cars`, so the door reads the pile and the
    /// bound from one answer. Absent on an older payload → `None`, which
    /// the door reads as unread, never as a bound.
    #[serde(default)]
    pub held_review_bound: Option<i32>,
    /// Cars waiting for a gate bay under which the gates' buffer is short
    /// (backlog 9dbac3e7). Read against the line as [`Gates::floor`].
    /// Absent on an older payload → `None`: unread, never a floor.
    #[serde(default)]
    pub gate_queue_floor: Option<i32>,
}

pub fn policy_thresholds(policy: Option<&DeliveryPolicyRow>) -> PolicyThresholds {
    PolicyThresholds {
        stall_hours: policy.map(|p| p.stall_hours),
        max_red_trains: policy.map(|p| p.max_red_trains),
        held_review_bound: policy.map(|p| p.held_review_bound),
        gate_queue_floor: policy.map(|p| p.gate_queue_floor),
    }
}

/// A green gate-run whose branch has no car — gated green, never parked,
/// so it never reached the dock and cannot board. The read-model's cheap
/// stranded signal, the same cross-ref `boss orient` runs (§9a: one
/// derivation, not a second definition — this operates on `Job` structs
/// where orient's operates on JSON, because the two live in different
/// crates; the RULE is identical and pinned by a test each side).
///
/// Carries the PACKET, not just the branch: the web approach lane draws
/// a wagon per row and needs the gate-run's id to open it and its head
/// to label it. Those used to be recovered client-side by re-scanning a
/// window of gate-runs — which is exactly how a second, poorer copy of
/// "is this green spent?" grew in `apps/web/src/it/yard/yard.ts` and
/// drew a phantom wagon for a re-railed branch all day on 2026-09-10.
/// Served here, the lens has nothing left to judge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrandedGreen {
    pub branch: String,
    /// The gate-run packet this green belongs to.
    pub packet_id: String,
    /// The head it gated, from `metadata.sha`, when it named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha: Option<String>,
    /// When the gate-run opened, as [`opened_since`] reads it.
    pub since: String,
}

/// A green gate-run no car claims: gated green, never parked. Held or
/// stranded is decided by ONE predicate — whether the gate-run carries
/// a `hold` reason — so the two lists cannot overlap or leave a gap
/// between them. A `hold` written as `true` (no reason) is still a
/// hold; the reason then reads "no reason recorded", the same words the
/// web approach lens uses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldGreen {
    pub branch: String,
    /// Why the operator gated without parking — the `hold` marker text.
    pub reason: String,
    /// When the gate-run opened, as [`opened_since`] reads it.
    pub since: String,
    /// The gate-run packet, so a surface can open it. See [`StrandedGreen`].
    pub packet_id: String,
    /// The head it gated, from `metadata.sha`, when it named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha: Option<String>,
}

/// A green gate-run that never became a car — the one classification
/// behind both `stranded` and `held`.
///
/// ONE DEFINITION, not a second copy (CLAUDE.md §9a): the rule lives in
/// [`crate::stranded`], which the CLI census and the conductor's
/// stranded-green ALARM read too. It drifted here once already — the
/// yard learned to exclude a re-railed or held green on 2026-09-08 and
/// the alarm did not, which filed four false STRANDED GREEN packets the
/// next morning (e60398dc). This function is now only the SHAPE
/// adapter: typed `Job`/`Step` in, the shared predicate's answer out.
fn unparked_green(
    gate_run: &Job,
    steps: &[Step],
    car_branches: &[String],
) -> Option<(String, Option<String>)> {
    let found =
        stranded::unparked_green(&gate_run.metadata, steps.iter().map(|s| &s.metadata), |b| {
            car_branches.iter().any(|c| c == b)
        })?;
    Some((found.branch, found.hold))
}

/// A gate-run is stranded when it is an unparked green WITHOUT a hold:
/// gated on purpose but forgotten. A held green is deliberately
/// waiting (a car that must land at a timed restart, or behind another
/// car) and lists under [`held_greens`] instead.
fn gate_run_is_stranded(gate_run: &Job, steps: &[Step], car_branches: &[String]) -> Option<String> {
    match unparked_green(gate_run, steps, car_branches) {
        Some((branch, None)) => Some(branch),
        _ => None,
    }
}

/// Every stranded green among `(gate_run, steps)` pairs, de-duped and
/// sorted — branch names an operator can rescue or drop.
pub fn stranded_greens(
    gate_runs: &[(Job, Vec<Step>)],
    car_branches: &[String],
) -> Vec<StrandedGreen> {
    let mut out: Vec<StrandedGreen> = Vec::new();
    for (g, steps) in gate_runs {
        if let Some(branch) = gate_run_is_stranded(g, steps, car_branches)
            && !out.iter().any(|s| s.branch == branch)
        {
            out.push(StrandedGreen {
                branch,
                packet_id: g.id.to_string(),
                sha: sha_of(g),
                since: opened_since(g),
            });
        }
    }
    out.sort_by(|a, b| a.branch.cmp(&b.branch));
    out
}

/// The head a gate-run gated, from `metadata.sha`. Blank is no sha — a
/// reaped or refused run carries the key with nothing in it, and a
/// surface drawing an empty head is worse than one drawing none.
fn sha_of(g: &Job) -> Option<String> {
    meta_str(&g.metadata, "sha")
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
}

/// Every HELD green among `(gate_run, steps)` pairs — unparked greens
/// carrying a `hold` reason — de-duped by branch (first seen wins) and
/// sorted. Rendered in its own list, in a neutral colour: a brake
/// deliberately on is not an alarm.
pub fn held_greens(gate_runs: &[(Job, Vec<Step>)], car_branches: &[String]) -> Vec<HeldGreen> {
    let mut out: Vec<HeldGreen> = Vec::new();
    for (g, steps) in gate_runs {
        if let Some((branch, Some(reason))) = unparked_green(g, steps, car_branches)
            && !out.iter().any(|h| h.branch == branch)
        {
            out.push(HeldGreen {
                branch,
                reason,
                since: opened_since(g),
                packet_id: g.id.to_string(),
                sha: sha_of(g),
            });
        }
    }
    out.sort_by(|a, b| a.branch.cmp(&b.branch));
    out
}

/// The verdict a gate-run recorded, read off any of its steps'
/// `metadata.verdict` — the same field `stranded_greens` reads for
/// green, generalized. `None` means no step has reported yet: the gate
/// is still running (in-flight). The runner writes exactly one verdict
/// onto the `record-verdict` step (`green` / `failed` / `lost` /
/// `unreadable`), so the first non-empty one is the answer.
/// The verdict a gate-run records when it was stood down before any
/// runner pod existed — `boss gate --withdraw`, or the conductor's
/// orphan settle deferring to a car's current green (backlog 8d7d0a2b,
/// gate-run.toml's `withdrawn` terminal). One spelling, read by the
/// yard here and written by boss-cli through it.
pub const WITHDRAWN_VERDICT: &str = "withdrawn";

fn gate_run_verdict(steps: &[Step]) -> Option<&str> {
    steps
        .iter()
        .find_map(|s| meta_str(&s.metadata, "verdict"))
        .filter(|v| !v.is_empty())
}

/// The failing check a red gate-run named, from its receipt — the
/// entries whose `result` is not `pass`, joined `a, b`. The receipt is a
/// JSON STRING in the `record-verdict` step's `metadata.receipt` (the
/// same encoding `boss receipt` parses), so it needs a second parse; a
/// runner that died before a receipt leaves prose there, which fails the
/// parse and correctly reads as "no named check". `None` when nothing
/// was named.
///
/// TWO SHAPES, BOTH REAL. `infra/gate.sh` writes `checks` — every check
/// with its result and its duration — but until 2026-09-09 the runner
/// reduced its receipt to `{verdict, head, mode, fails}` before
/// reporting, so no receipt reaching a packet HAD a `checks` array and
/// this reader was silent on every real gate-run. It now reports the
/// whole receipt. `checks` is the primary record and wins; `fails` is
/// read for the receipts already sitting on landed cars, which nothing
/// will rewrite.
fn failing_check(steps: &[Step]) -> Option<String> {
    let failed = failing_checks(&gate_run_receipt(steps)?)?;
    (!failed.is_empty()).then(|| failed.join(", "))
}

/// The receipt on a gate-run's `record-verdict` step, parsed — `None`
/// when no step carries one or it is not JSON (a runner that died before
/// a receipt leaves prose there). The one parse [`failing_check`] and
/// [`failed_line`] both read, so the check a car names and the line it
/// quotes come from the same record.
fn gate_run_receipt(steps: &[Step]) -> Option<Value> {
    let raw = steps
        .iter()
        .find_map(|s| meta_str(&s.metadata, "receipt"))?;
    serde_json::from_str(raw).ok()
}

/// The failed checks a receipt names, in its order (see
/// [`failing_check`] for the two shapes). `None` when neither shape is
/// present. ONE definition, in `crate::flake`, since 2026-09-18: the
/// re-gate that records a flake names the prior's checks off the same
/// read the garage names them with (36cc4913).
fn failing_checks(receipt: &Value) -> Option<Vec<String>> {
    crate::flake::failing_checks(receipt)
}

/// Longest `failed_line` the garage will carry, in chars. It is a
/// status line beside the check's name, not the excerpt — the packet
/// has the whole excerpt.
const FAILED_LINE_CHARS: usize = 200;

// Kept equal to the inline runner's RE_ERROR by the test below: the
// runner is delivered as one ConfigMap file, so it cannot import Rust.
const ERROR_LINE_PATTERN: &str = r"^\s*(?:[0-9]+\s+)?(error(\[E\d{4}\])?|Error|ERROR)[: ]";

/// WHY the red gate-run failed, in one line: the first line of the
/// failed check's `fails_excerpt` that reads as the failure. Since #372
/// (backlog 5708cbd5) the receipt carries `fails_excerpt: {check: text}`
/// — the same lines the runner replays to its pod log — and the garage
/// still said only WHICH check, so an operator opened the packet to read
/// an assertion that was one field away (backlog 6730dccb).
///
/// The excerpt read is the first failed check (in the receipt's own
/// order, as [`failing_check`] lists them) that has one, so the line
/// matches the head of the car's `failed_check`; a receipt naming no
/// checks reads the first excerpt in key order. Within it, the line is
/// the first that MARKS the failure, the markers tried in the order
/// `panicked at`, `assertion`, error (including `error[E0308]:`),
/// `FAILED` — causes before cargo summaries, like the runner's own
/// extractor's, ranked — so a test excerpt yields its panic line, not
/// its `---- stdout ----` header and not the `test … FAILED` roll-call
/// the runner's 40 lines of context can carry above it, and a clippy
/// excerpt its `error:`, not its `Checking` preamble. With no marker,
/// the first non-empty line that is not the
/// runner's own "... (N … omitted" note. Bounded to
/// [`FAILED_LINE_CHARS`] with a trailing ellipsis, so the bound shows.
/// `None` for a receipt from before the field existed, an empty
/// excerpt, or no receipt at all — an absence, never a fabricated why.
fn failed_line(steps: &[Step]) -> Option<String> {
    let receipt = gate_run_receipt(steps)?;
    let excerpts = receipt.get("fails_excerpt").and_then(Value::as_object)?;
    let named = failing_checks(&receipt).unwrap_or_default();
    let text = named
        .iter()
        .find_map(|check| excerpts.get(check).and_then(Value::as_str))
        .or_else(|| excerpts.values().find_map(Value::as_str))?;
    let lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let error = regex::Regex::new(ERROR_LINE_PATTERN).ok()?;
    let marked = ["panicked at", "assertion"]
        .iter()
        .find_map(|m| lines.clone().find(|l| l.contains(m)))
        .or_else(|| {
            lines.clone().find(|l| {
                error.is_match(l)
                    && !l.starts_with("error: could not compile")
                    && !l.starts_with("error: aborting due to")
            })
        })
        .or_else(|| lines.clone().find(|l| error.is_match(l)))
        .or_else(|| lines.clone().find(|l| l.contains("FAILED")));
    let line = marked.or_else(|| lines.clone().find(|l| !l.starts_with("... (")))?;
    let mut bounded: String = line.chars().take(FAILED_LINE_CHARS).collect();
    if line.chars().count() > FAILED_LINE_CHARS {
        bounded.push('…');
    }
    Some(bounded)
}

/// One gate currently being assessed — an open gate-run that has not
/// reported a verdict. The Approach draws these into its parallel gate
/// SLOTS so capacity and usage read at a glance.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveGate {
    pub branch: String,
    pub packet_id: String,
    /// When the run began occupying its bay: its [`LAUNCHED_AT`] stamp
    /// (its Job was created), else — a run with no launch stamp, filed
    /// and started in one act — the `opened_at` instant `boss gate`
    /// stamps (RFC3339), else the row's `opened_on` date (see
    /// [`opened_since`]). A string either way — a reader that parses an
    /// instant gets the elapsed time a gate bay needs; one that only knew
    /// the date keeps reading. Never the filing of a run that waited in
    /// line: on 2026-10-17 a bay read "since 16:37" for a gate launched
    /// after 19:40 (backlog e6e72ee7); its wait is [`Self::queued_seconds`].
    pub since: String,
    /// True when this run has been "active" longer than a gate Job can
    /// physically live: it is not gating, it is a corpse holding a slot.
    /// A gate pod that dies without recording a verdict leaves its packet
    /// at `record-verdict` forever, and the surface then draws it exactly
    /// like a healthy run — on 2026-09-04 two such ghosts sat in the
    /// gates section for 17 hours with their branches long since landed,
    /// and a third silently ate a car that was never gated at all.
    #[serde(default)]
    pub stale: bool,
    /// The train this run tests, when it is a TRAIN gate (128b5496:
    /// `metadata.train_gate` true, `metadata.train` the pr-train id) —
    /// `None` for a car's gate. The floor reads it to draw the bay as
    /// the train under test rather than as a PR car (2026-09-14).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub train: Option<String>,
    /// The [`LAUNCHED_AT`] stamp — when this run's Job was created —
    /// as recorded, or `None` on a run filed before 2026-09-28.
    #[serde(default)]
    pub launched_at: Option<String>,
    /// How long the run waited in line before its Job existed, in
    /// seconds: `launched_at` less `opened_at`. `None` when either is
    /// missing — an unstamped wait is unknown, never zero.
    #[serde(default)]
    pub queued_seconds: Option<i64>,
    /// How long its Job has been running, in seconds, from
    /// [`run_started`]. `None` without a clock or a stamp.
    #[serde(default)]
    pub running_seconds: Option<i64>,
    /// The yard's own word that this run has been RUNNING longer than
    /// [`crate::region_states::RUN_PAST_MEDIAN_TIMES`] of the measured
    /// median ([`Gates::typical_seconds`]) — the bay worth a look. Its
    /// wait in line never counts toward it (backlog 4d088a7e: a gate
    /// queued 46 minutes and running 14 read as "going for an hour").
    /// False when nothing was measured: no median, no claim.
    #[serde(default)]
    pub troubled: bool,
}

/// The metadata key `boss gate` stamps on a gate-run the moment it has
/// created the run's Job — the instant the RUN began, as distinct from
/// `opened_at` (the packet was filed) and [`QUEUED_AT`] (it took a place
/// in line). ONE DEFINITION, because the verb writes it and this module
/// reads it (CLAUDE.md §9a).
///
/// WHY (backlog 4d088a7e, 2026-09-28). Gate-run 6d5d85fb opened at
/// 01:44Z, waited 46 minutes five-to-nine deep in the line, and ran 14;
/// with nothing on the packet saying when its pod started, every surface
/// could show only the packet's age, and the answer to "what is the gate
/// that has been going for an hour doing" took kubectl. Its `launched`
/// trigger step is no substitute: a trigger completes when the packet is
/// ADMITTED, before any wait.
pub const LAUNCHED_AT: &str = "launched_at";

/// When a gate-run's Job began running: its [`LAUNCHED_AT`] stamp, else
/// its `opened_at`. The fallback is exact for the conductor's gates,
/// which are filed and started in one act and never wait in line, and
/// over-states only a run a pre-2026-09-28 `boss gate` launched after a
/// wait — the reading every surface gave before, not a new error.
pub(crate) fn run_started(g: &Job) -> Option<chrono::DateTime<chrono::Utc>> {
    meta_str(&g.metadata, LAUNCHED_AT)
        .and_then(parse_instant)
        .or_else(|| meta_str(&g.metadata, "opened_at").and_then(parse_instant))
}

/// The metadata key a gate-run carries while it is WAITING for a
/// concurrency slot rather than running in one.
///
/// ONE DEFINITION, because two readers need it (CLAUDE.md §9a):
/// `boss gate` stamps it when the build node is at the bound and clears
/// it the instant it creates the runner Job, and this module reads it to
/// keep a waiting run out of the gate bays. A queued run has no Job, no
/// pod and no workspace — counted as active it would fill a bay that is
/// genuinely free, and past [`GATE_MAX_ACTIVE_HOURS`] it would render
/// `stale`, reporting a corpse for a run that never started. The value
/// is the RFC3339 instant the place in line was taken, which is also the
/// queue's ordering key: oldest first.
pub const QUEUED_AT: &str = "queued_at";

/// Where the resident supervisor last placed a waiting request in the
/// bay line, on the packet itself: `{position, reason}`, e.g. "position
/// 2: behind 1 train gate; urgent: answers urgent item 47601829"
/// (backlog 64d960e7). The supervisor orders its line by urgency, a
/// release at the dock and an age cap as well as by arrival, so arrival
/// alone no longer says who is next; this module reads the place back
/// rather than keep a second copy of that order.
pub const QUEUE_PLACE: &str = "gate_queue_place";

/// PURE: the bay-line position a resident request carries, if any.
fn recorded_place(g: &Job) -> Option<u64> {
    g.metadata
        .get(QUEUE_PLACE)
        .and_then(|p| p.get("position"))
        .and_then(Value::as_u64)
}

/// Is this gate-run waiting for a slot rather than holding one?
///
/// A BLANK marker is no marker: `queued_at: ""` is what a metadata merge
/// that wrote an empty string instead of deleting the key leaves behind,
/// and reading that as "queued" would hide a genuinely running gate from
/// the bays.
pub(crate) fn queued_for_a_slot(g: &Job) -> bool {
    if crate::gate_reservation::durable_presence(&g.metadata) {
        return crate::gate_reservation::waiting_for_native(&g.metadata);
    }
    meta_str(&g.metadata, QUEUED_AT).is_some_and(|s| !s.is_empty())
}

/// How long a gate-run may legitimately stay active before the surface
/// calls it dead. This is the gate Job's own `activeDeadlineSeconds`
/// (10800 = 3h) from `infra/gate-runner/gate-runner.yaml`: past it,
/// Kubernetes has already killed the Job, so a packet still claiming to
/// gate cannot be. CLAUDE.md §9a — the number lives in two places and
/// the manifest is the authority; move this if that moves. A ceiling,
/// not an expectation: a normal gate finishes in ~15-90 min.
pub const GATE_MAX_ACTIVE_HOURS: i64 = 3;

/// One gate-run WAITING for a slot: filed, ordered, but not running.
///
/// `boss gate --wait` takes a place in line when the build node is at
/// its concurrency bound rather than refusing (db7f7b73), and a queued
/// run is correctly kept out of the bays — but nothing showed it, so
/// three busy bays with two waiting looked exactly like three busy bays,
/// and an operator watching the floor could not tell a queued gate from
/// one that never launched. This is that missing lane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedGate {
    pub branch: String,
    pub packet_id: String,
    /// Supervisor copied only from the original qualified acceptance.
    #[serde(default)]
    pub next_owner: Option<String>,
    /// The [`QUEUED_AT`] stamp — when the place in line was taken, which
    /// is also the ordering key.
    pub queued_at: String,
    /// Place in line: 1-based; zero states that original order is unknown.
    pub position: i32,
    /// How long it has waited so far, in seconds. `None` without a clock
    /// or with a stamp that does not parse — absence is not evidence.
    pub waiting_seconds: Option<i64>,
    /// How much longer it is expected to wait, in seconds — see
    /// [`estimated_waits`]. `None` when nothing has been measured: a
    /// wait nobody can derive is reported unknown, never invented.
    pub estimated_wait_seconds: Option<i64>,
    /// The train this run tests when it is a train gate; see
    /// [`ActiveGate::train`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub train: Option<String>,
}

/// The gate slots the Approach renders: how many gates run at once
/// (`capacity`, from the delivery policy — never a constant baked into
/// the page), which cars occupy them right now (`active`), and who is
/// waiting for one (`queued`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gates {
    pub capacity: i32,
    pub active: Vec<ActiveGate>,
    /// The line, in its own order. Empty on an older payload.
    #[serde(default)]
    pub queued: Vec<QueuedGate>,
    /// The gate duration this window MEASURED (median seconds, from a
    /// run's Job to its verdict — its RUNNING time, never its wait in
    /// line, since backlog 4d088a7e), which every estimate above and
    /// every bay's [`ActiveGate::troubled`] is derived from. `None` when no run in the
    /// window can be measured; a surface then says so rather than
    /// drawing a wait from a constant.
    #[serde(default)]
    pub typical_seconds: Option<i64>,
    /// The cars waiting against the delivery policy's floor
    /// ([`gate_floor`], backlog 9dbac3e7). `None` when the policy was not
    /// read, and on an older payload: a floor nobody read is not a floor.
    #[serde(default)]
    pub floor: Option<GateFloor>,
}

/// THE GATES' QUEUE FLOOR, READ BESIDE THE LINE (backlog 9dbac3e7;
/// fb016721, David 2026-12-03: "we like to have at least a few cars always
/// waiting" at the gates, and "the yard reports the floor beside the
/// queue"). Read at 20:17Z that day, 2 of 3 bays ran with nothing queued
/// while about 1,300 build steps were ready: the constraint starved while
/// work waited, and nothing but an operator's eye said so.
///
/// A reading, not a reaction: it starts nothing. How many builds a
/// shortfall asks for is [`crate::station_feed::builds_to_start`], which
/// also counts the builds already on their way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateFloor {
    /// The delivery policy's `gate_queue_floor`.
    pub floor: i32,
    /// Cars waiting for a bay: the open CAR gate-runs in the line. A gate
    /// running in a bay is past the buffer, and a train's own gate or
    /// main's full gate carries no builder's car (`is_train_gate`,
    /// `is_main_gate`), so none of the three counts.
    pub waiting: usize,
    /// `waiting` is under `floor`: the buffer in front of the gates is short.
    pub below: bool,
    /// The line a surface prints, `queue N / floor F`.
    pub reading: String,
}

/// The cars of `queued` (the line [`gates_with_acceptances`] built from
/// `gate_runs`) against the policy's floor, or `None` when no policy was
/// read. A queued run that cannot be found in `gate_runs`, or whose source
/// cannot be read, counts as a car: counted short, the floor would ask for
/// a build the line already holds.
pub fn gate_floor(
    policy: Option<&DeliveryPolicyRow>,
    gate_runs: &[(Job, Vec<Step>)],
    queued: &[QueuedGate],
) -> Option<GateFloor> {
    let floor = policy?.gate_queue_floor;
    let waiting = queued
        .iter()
        .filter(|q| {
            !gate_runs
                .iter()
                .find(|(g, _)| g.id.to_string() == q.packet_id)
                .is_some_and(|(g, _)| {
                    crate::stranded::is_train_gate(&g.metadata)
                        || crate::full_gate_on_main::is_main_gate(&g.metadata)
                })
        })
        .count();
    let below = usize::try_from(floor).is_ok_and(|floor| waiting < floor);
    Some(GateFloor {
        floor,
        waiting,
        below,
        reading: format!("queue {waiting} / floor {floor}"),
    })
}

/// The instant a gate-run reported its verdict: the verdict step's
/// server-stamped `completed_at`, else the conductor's `completed_at`
/// metadata stamp, else the job's `closed_at` (a gate-run closes on its
/// verdict). Three readers because a run recorded by an older path
/// carries only the last of them, and a duration that cannot be read is
/// simply not measured.
fn verdict_instant(job: &Job, steps: &[Step]) -> Option<chrono::DateTime<chrono::Utc>> {
    steps
        .iter()
        .find(|s| meta_str(&s.metadata, "verdict").is_some_and(|v| !v.is_empty()))
        .and_then(|s| {
            s.completed_at
                .or_else(|| completed_at(Some(s)).and_then(parse_instant))
        })
        .or_else(|| meta_str(&job.metadata, "closed_at").and_then(parse_instant))
}

/// Every gate duration this window can MEASURE, in seconds: the run's
/// start ([`run_started`] — its Job, not its filing, since backlog
/// 4d088a7e: a queue is not a slow gate) to the verdict instant. Only a
/// JUDGED run counts — `lost` and
/// `unreadable` measure a death, not a gate — and a span past
/// [`GATE_MAX_ACTIVE_HOURS`] is a corpse the reaper settled rather than
/// a slow gate, so it is dropped. A run missing either end is not
/// guessed at.
fn gate_durations(gate_runs: &[(Job, Vec<Step>)]) -> Vec<i64> {
    let ceiling = GATE_MAX_ACTIVE_HOURS * 3600;
    gate_runs
        .iter()
        .filter(|(_, steps)| matches!(gate_run_verdict(steps), Some("green" | "failed")))
        .filter_map(|(g, steps)| {
            let started = run_started(g)?;
            let done = verdict_instant(g, steps)?;
            Some((done - started).num_seconds())
        })
        .filter(|s| *s > 0 && *s <= ceiling)
        .collect()
}

/// How long a gate takes HERE, measured: the median of
/// [`gate_durations`]. The median, not the mean, because one reaped
/// three-hour run would drag an average across every estimate on the
/// floor. `None` when the window measured nothing.
fn typical_gate_seconds(gate_runs: &[(Job, Vec<Step>)]) -> Option<i64> {
    let mut d = gate_durations(gate_runs);
    if d.is_empty() {
        return None;
    }
    d.sort_unstable();
    d.get(d.len() / 2).copied()
}

/// The wait each place in line can expect, in seconds — one entry per
/// queued run, in queue order.
///
/// The model is the floor itself: each slot frees when the run in it
/// reaches the measured `typical` duration, a slot the policy allows but
/// nothing occupies frees now, and each queued run takes the earliest
/// free slot and holds it for a whole gate. A run whose start cannot be
/// read is assumed to have just started, so its slot's estimate is the
/// long one: over-stating a wait leaves an operator early, under-stating
/// it makes a working queue look stuck.
fn estimated_waits(
    active: &[ActiveGate],
    capacity: i32,
    queued: usize,
    typical: i64,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<i64> {
    let mut free: Vec<i64> = active
        .iter()
        .map(|a| {
            // What the run has SPENT is its running time: a bay does not
            // free sooner because its run waited in line first (backlog
            // 4d088a7e).
            let elapsed = a
                .running_seconds
                .unwrap_or_else(|| parse_instant(&a.since).map_or(0, |t| (now - t).num_seconds()));
            (typical - elapsed).max(0)
        })
        .collect();
    // Slots the policy allows that nothing holds are free right now.
    free.resize(free.len().max(usize::try_from(capacity).unwrap_or(0)), 0);
    (0..queued)
        .map(|_| {
            let Some(i) = (0..free.len()).min_by_key(|i| free[*i]) else {
                return 0;
            };
            let wait = free[i];
            free[i] = wait + typical;
            wait
        })
        .collect()
}

/// The line waiting for a slot, in the order the system of record set:
/// oldest [`QUEUED_AT`] first, branch breaking a tie so the order is
/// total and the same across polls.
fn queued_gates(
    gate_runs: &[(Job, Vec<Step>)],
    active: &[ActiveGate],
    capacity: i32,
    now: Option<chrono::DateTime<chrono::Utc>>,
    acceptances: &[crate::conditional_metadata::Receipt],
) -> (Vec<QueuedGate>, Option<i64>) {
    let mut waiting: Vec<(String, String, &Job, bool)> = gate_runs
        .iter()
        .filter(|(g, steps)| g.status == JobStatus::Open && gate_run_verdict(steps).is_none())
        .filter(|(g, _)| queued_for_a_slot(g))
        .filter(|(g, _)| !crate::gate_move::succeeded(g, gate_runs))
        .filter_map(|(g, _)| {
            if crate::gate_reservation::durable_presence(&g.metadata) {
                // Its own acceptance, or the one it inherited when it was
                // moved here from another host: BOTH halves of the key, so
                // a tie is broken as before the move (review 2504a449 F1).
                let (stamp, tie) = acceptances
                    .iter()
                    .find(|r| r.job_id == g.id)
                    .and_then(|r| crate::gate_move::line_key(g, r).ok())
                    .map_or_else(
                        || (String::new(), g.id.to_string()),
                        |key| {
                            let nanos = chrono::SecondsFormat::Nanos;
                            (
                                key.accepted_at.to_rfc3339_opts(nanos, true),
                                key.accepted_as.to_string(),
                            )
                        },
                    );
                Some((stamp, tie, g, true))
            } else {
                let stamp = meta_str(&g.metadata, QUEUED_AT).filter(|s| !s.is_empty())?;
                let branch = meta_str(&g.metadata, "branch").filter(|s| !s.is_empty())?;
                Some((stamp.to_owned(), branch.to_owned(), g, false))
            }
        })
        .collect();
    // ONE LINE ACROSS BOTH OWNERS (backlog b56bfc29): by the instant
    // each place was taken — a legacy `queued_at`, a resident's original
    // acceptance — as the supervisor and a legacy waiter now both count
    // it, and never every legacy place first. Compared as instants, not
    // strings: the two owners write different fractional precisions. A
    // resident whose acceptance cannot be read has no instant and goes
    // last, unnumbered (`unknown_order` below).
    waiting.sort_by(|a, b| {
        let (ta, tb) = (parse_instant(&a.0), parse_instant(&b.0));
        (ta.is_none(), ta)
            .cmp(&(tb.is_none(), tb))
            .then_with(|| a.1.cmp(&b.1))
    });
    // THE SUPERVISOR'S ORDER WHERE IT HAS STATED ONE (backlog 64d960e7):
    // the residents it has placed keep the slots arrival gave them as a
    // set, permuted into the order of their recorded positions. A legacy
    // place, and a resident not yet placed, stays where arrival put it.
    let slots: Vec<usize> = (0..waiting.len())
        .filter(|&i| waiting[i].3 && recorded_place(waiting[i].2).is_some())
        .collect();
    let mut placed: Vec<_> = slots.iter().map(|&i| waiting[i].clone()).collect();
    placed.sort_by_key(|w| recorded_place(w.2));
    for (slot, entry) in slots.into_iter().zip(placed) {
        waiting[slot] = entry;
    }
    let unknown_order = waiting
        .iter()
        .any(|(stamp, _, _, resident)| *resident && stamp.is_empty());
    let typical = typical_gate_seconds(gate_runs);
    let waits = match (now, typical) {
        (Some(n), Some(t)) => estimated_waits(active, capacity, waiting.len(), t, n),
        _ => Vec::new(),
    };
    let queued = waiting
        .iter()
        .enumerate()
        .map(|(i, (stamp, _, g, resident))| {
            let source = crate::gate_reservation::source_metadata(&g.metadata).ok();
            QueuedGate {
                branch: source
                    .and_then(|md| meta_str(md, "branch"))
                    .unwrap_or("unreadable resident request")
                    .to_string(),
                packet_id: g.id.to_string(),
                next_owner: acceptances
                    .iter()
                    .find(|r| r.job_id == g.id)
                    .and_then(|r| crate::gate_reservation::acceptance(g, r).ok())
                    .map(|s| s.supervisor),
                queued_at: stamp.to_string(),
                position: if *resident && unknown_order {
                    0
                } else {
                    i32::try_from(i + 1).unwrap_or(i32::MAX)
                },
                waiting_seconds: now
                    .zip(parse_instant(stamp))
                    .map(|(n, t)| (n - t).num_seconds()),
                estimated_wait_seconds: if *resident && unknown_order {
                    None
                } else {
                    waits.get(i).copied()
                },
                train: train_of_gate(g),
            }
        })
        .collect();
    (queued, typical)
}

/// The pr-train a gate-run tests, when it is a TRAIN gate (128b5496):
/// `metadata.train`, read only when `metadata.train_gate` is true, so a
/// car's run — whatever else its metadata says — names no train.
pub(crate) fn train_of_gate(g: &Job) -> Option<String> {
    crate::stranded::is_train_gate(&g.metadata)
        .then(|| meta_str(&g.metadata, "train").filter(|t| !t.is_empty()))
        .flatten()
        .map(str::to_string)
}

/// A car that gated RED and is waiting for rework — the garage. Named
/// with its failing check (when the verdict recorded one) and the line
/// that check failed on (when the receipt carries the excerpt) so an
/// operator reads WHAT to fix, and WHY, without opening the packet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GaragedCar {
    pub branch: String,
    /// The failing check the verdict named (`test`, `clippy`, …), or
    /// `None` when the receipt named none (a run that died outside a
    /// check).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_check: Option<String>,
    /// WHY: the first line of the failed check's excerpt that reads as
    /// the failure (the panic, the `error:`), bounded — as
    /// [`failed_line`] picks it. `None` when the receipt carries no
    /// `fails_excerpt` (every receipt before #372) or no excerpt for the
    /// check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_line: Option<String>,
    /// When the failing gate-run opened — the instant when stamped, else
    /// the date, as [`opened_since`] reads it.
    pub since: String,
    /// The gate-run packet, so a surface can open it. See [`StrandedGreen`].
    pub packet_id: String,
    /// The head it gated, from `metadata.sha`, when it named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha: Option<String>,
}

/// A car whose latest gate-run was NEVER JUDGED — the gate exit. The
/// reaper settles a dead runner as `lost` (no verdict was produced) and
/// a receipt that will not parse as `unreadable`; neither says anything
/// about the branch, which is why [`garage`] refuses to call them red.
/// They are not nothing, though: the change asked a question and got no
/// answer, so it is standing where an operator must re-gate it. Drawn on
/// its own siding for exactly that reason — "we do not know" must read
/// neither as rework nor as fine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimboCar {
    pub branch: String,
    /// The verdict as recorded — `lost` or `unreadable`.
    pub verdict: String,
    /// When the gate-run opened, as [`opened_since`] reads it.
    pub since: String,
    /// The gate-run packet, so a surface can open it.
    pub packet_id: String,
    /// The head it gated, from `metadata.sha`, when it named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha: Option<String>,
}

/// When a gate-run opened, as finely as the record knows it: the
/// `opened_at` instant `boss gate` stamps (RFC3339, whole seconds, `Z` —
/// `car::stamp`) when it is present and parses, else the row's
/// `opened_on` date. The date alone told a gate bay nothing about
/// elapsed time: every run opened "today" for a whole day. A stamp that
/// does not parse is no stamp.
fn opened_since(g: &Job) -> String {
    meta_str(&g.metadata, "opened_at")
        .filter(|s| parse_instant(s).is_some())
        .map_or_else(|| g.opened_on.to_string(), str::to_string)
}

/// The in-flight gates, sized to the policy's capacity. Active gate-runs
/// (open, no verdict yet) are sorted by `since` — the launch, else the
/// filing — then `branch` so slot assignment is deterministic — the same
/// run lands in the same slot across polls. (`since` is an RFC3339 UTC
/// stamp or a date, so the string order is the time order.)
pub fn gates(
    gate_runs: &[(Job, Vec<Step>)],
    capacity: i32,
    now: Option<chrono::DateTime<chrono::Utc>>,
) -> Gates {
    gates_with_acceptances(gate_runs, capacity, now, &[])
}

pub fn gates_with_acceptances(
    gate_runs: &[(Job, Vec<Step>)],
    capacity: i32,
    now: Option<chrono::DateTime<chrono::Utc>>,
    acceptances: &[crate::conditional_metadata::Receipt],
) -> Gates {
    // Past this instant a run has outlived the Job meant to be running it.
    let dead_before = now.map(|n| n - chrono::Duration::hours(GATE_MAX_ACTIVE_HOURS));
    // The measured median RUNNING time, which every bay is judged
    // against and every estimate in the line is derived from.
    let typical = typical_gate_seconds(gate_runs);
    let mut active: Vec<ActiveGate> = gate_runs
        .iter()
        .filter(|(g, _)| g.status == JobStatus::Open)
        .filter(|(_, steps)| gate_run_verdict(steps).is_none())
        // A run WAITING for a slot is not occupying one. See [`QUEUED_AT`].
        .filter(|(g, _)| !queued_for_a_slot(g))
        .filter_map(|(g, _)| {
            let branch = meta_str(&g.metadata, "branch").filter(|b| !b.is_empty())?;
            // `opened_at` is the RFC3339 instant; `opened_on` is only a
            // date, too coarse to tell a long-running gate from a dead
            // one on the same day. No stamp or no clock means no claim:
            // absence is not evidence.
            let opened_at = meta_str(&g.metadata, "opened_at").and_then(parse_instant);
            let launched =
                meta_str(&g.metadata, LAUNCHED_AT).filter(|s| parse_instant(s).is_some());
            // The run's own clock starts at its Job (backlog 4d088a7e):
            // the corpse deadline is the Job's `activeDeadlineSeconds`,
            // which a wait in line never spent.
            let started = run_started(g);
            let running_seconds = now.zip(started).map(|(n, s)| (n - s).num_seconds());
            Some(ActiveGate {
                branch: branch.to_string(),
                packet_id: g.id.to_string(),
                // The bay is occupied from its Job, never from the run's
                // place in line (backlog e6e72ee7): the wait is
                // `queued_seconds`, not the bay's age.
                since: launched.map_or_else(|| opened_since(g), str::to_string),
                stale: match (dead_before, started) {
                    (Some(cutoff), Some(at)) => at < cutoff,
                    _ => false,
                },
                train: train_of_gate(g),
                launched_at: launched.map(str::to_string),
                queued_seconds: launched
                    .and_then(parse_instant)
                    .zip(opened_at)
                    .map(|(l, o)| (l - o).num_seconds().max(0)),
                running_seconds,
                troubled: running_seconds
                    .zip(typical)
                    .is_some_and(|(r, t)| r > t * crate::region_states::RUN_PAST_MEDIAN_TIMES),
            })
        })
        .collect();
    active.sort_by(|a, b| a.since.cmp(&b.since).then_with(|| a.branch.cmp(&b.branch)));
    // The line waiting for one of those slots, and the measured gate
    // duration every estimate in it is derived from.
    let (queued, typical_seconds) = queued_gates(gate_runs, &active, capacity, now, acceptances);
    Gates {
        capacity,
        active,
        queued,
        typical_seconds,
        // The policy is the status's input, not the line's: read against
        // the line in [`build_status_for`].
        floor: None,
    }
}

/// The garage: cars whose MOST-RECENT gate-run is red. A branch that
/// failed then re-gated green is fixed and does not show — so gate-runs
/// are grouped by branch, the latest kept (by the `opened_at` instant,
/// falling back to `opened_on`, tie-broken by packet id so the order is
/// total), and the garage is every branch
/// whose latest verdict is `failed`: a red that a check actually judged.
/// `lost` and `unreadable` are NOT reds — a lost run says "no verdict was
/// produced" (the runner died, the reaper buried it), an unreadable one
/// says the receipt could not be parsed — and a branch nobody judged is
/// not awaiting rework. Measured 2026-09-05: the garage held
/// fix/lean-ci-builds on a reaper-settled `lost` run while the branch's
/// head was already reachable from main, drawing rework where there was
/// none. In-flight runs (no verdict) do not count as the latest state: a
/// branch being re-gated right now is in the SLOTS, not the garage, so a
/// still-running retry is only kept as latest when it is the sole run.
/// Sorted by branch for a stable render.
///
/// This is the garage before any red's park item is read: every red is
/// rework. The yard reads the items and calls [`garage_and_settled`].
pub fn garage(gate_runs: &[(Job, Vec<Step>)], settled_branches: &[String]) -> Vec<GaragedCar> {
    garage_and_settled(gate_runs, settled_branches, &[]).0
}

/// A red the garage no longer counts because the backlog item it was
/// built for has CLOSED (or been cancelled) — the work was done another
/// way, folded, or declined (backlog 730c3985). Shown apart rather than
/// dropped, the way a retired red keeps its marker: the red happened,
/// and the item's close is the fact that says nobody owes its rework.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettledRed {
    pub branch: String,
    /// The failing check the verdict named, as [`GaragedCar`] carries it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_check: Option<String>,
    /// When the red gate-run opened, as [`opened_since`] reads it.
    pub since: String,
    /// The red gate-run packet.
    pub packet_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha: Option<String>,
    /// The item the run parked for ([`park_item_of`]).
    pub item: String,
    /// `closed` or `cancelled` — the item's status as read.
    pub item_status: String,
    /// The item's close: its `metadata.closed_at` instant when stamped,
    /// else its `closed_on` date.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<String>,
    /// The item's recorded `outcome` (completed, stale, duplicate, …),
    /// when its close recorded one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
}

/// The item a gate-run was built for, as `boss gate` stamps it on the
/// run: `park_backlog_item`, else `park_partial_item` (a partial car's
/// parent — when the parent closes, no piece of it is owed either).
/// `None` for a run that names neither (`--park-no-item`, `--park-design`,
/// or a bare gate): such a red is settled only the older ways.
pub fn park_item_of(g: &Job) -> Option<&str> {
    [crate::car::PARK_BACKLOG_ITEM, crate::car::PARK_PARTIAL_ITEM]
        .into_iter()
        .find_map(|key| {
            meta_str(&g.metadata, key)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
}

/// The JUDGED reds: the latest run per unsettled branch whose verdict is
/// `failed`. Green is fixed; lost and unreadable were never judged (they
/// are [`limbo`]); an in-flight run has no verdict.
fn latest_reds<'a>(
    gate_runs: &'a [(Job, Vec<Step>)],
    settled_branches: &[String],
) -> impl Iterator<Item = (&'a str, &'a Job, &'a [Step])> {
    unsettled_latest(gate_runs, settled_branches)
        .into_iter()
        .filter(|(_, _, steps)| gate_run_verdict(steps) == Some("failed"))
}

/// The items every red the garage would hold was built for — what the
/// yard handler reads before it calls [`garage_and_settled`]. Distinct,
/// in no promised order.
pub fn garage_item_ids(gate_runs: &[(Job, Vec<Step>)], settled_branches: &[String]) -> Vec<String> {
    let mut ids: Vec<String> = latest_reds(gate_runs, settled_branches)
        .filter_map(|(_, g, _)| park_item_of(g))
        .map(str::to_string)
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

/// The garage, and the reds its items' closes settled (backlog
/// 730c3985). `items` is what the caller READ of the reds' park items: a
/// red whose item is in it and closed or cancelled is a [`SettledRed`];
/// every other red — its item open, absent from `items` because the read
/// failed or the caller's scope does not admit it, or naming no item —
/// stays in the garage. An item nobody could read settles nothing: the
/// red is shown as rework rather than hidden on a guess.
///
/// Measured 2026-12-24: 11 of the garage's 24 reds were built for an
/// item that had closed, including its oldest. A red never parks, so no
/// car settles it; none records a landed successor for `boss gate
/// --retire --superseded-by`; and the build queue no longer holds the
/// item, so no builder would ever rework it. Both lists sorted by branch.
pub fn garage_and_settled(
    gate_runs: &[(Job, Vec<Step>)],
    settled_branches: &[String],
    items: &[Job],
) -> (Vec<GaragedCar>, Vec<SettledRed>) {
    let closed_item = |id: &str| {
        items
            .iter()
            .filter(|i| matches!(i.status, JobStatus::Closed | JobStatus::Cancelled))
            .find(|i| i.id.to_string() == id)
    };
    let mut garaged = Vec::new();
    let mut settled = Vec::new();
    for (branch, g, steps) in latest_reds(gate_runs, settled_branches) {
        match park_item_of(g).and_then(closed_item) {
            Some(item) => settled.push(SettledRed {
                branch: branch.to_string(),
                failed_check: failing_check(steps),
                since: opened_since(g),
                packet_id: g.id.to_string(),
                sha: sha_of(g),
                item: item.id.to_string(),
                item_status: if item.status == JobStatus::Cancelled {
                    "cancelled"
                } else {
                    "closed"
                }
                .to_string(),
                closed_at: meta_str(&item.metadata, "closed_at")
                    .map(str::to_string)
                    .or_else(|| item.closed_on.map(|d| d.to_string())),
                outcome: meta_str(&item.metadata, crate::job_outcome::OUTCOME_KEY)
                    .map(str::to_string),
            }),
            None => garaged.push(GaragedCar {
                branch: branch.to_string(),
                failed_check: failing_check(steps),
                failed_line: failed_line(steps),
                since: opened_since(g),
                packet_id: g.id.to_string(),
                sha: sha_of(g),
            }),
        }
    }
    garaged.sort_by(|a, b| a.branch.cmp(&b.branch));
    settled.sort_by(|a, b| a.branch.cmp(&b.branch));
    (garaged, settled)
}

/// The gate exit: cars whose most-recent gate-run was never judged —
/// `lost` (the runner died, the reaper buried it), `unreadable` (the
/// receipt would not parse), or `refused` (a component declined out
/// loud, with a reason: a disk floor, a lint that could not reach its
/// registry). The third word arrived with the verdict enum that can
/// carry it (backlog ff5b9634); before that a refusal could only be
/// filed as `lost` and stood here by accident of the wrong word.
/// Claiming it deliberately is what keeps the partition total — a
/// verdict in neither lane draws the branch NOWHERE, and a car nobody
/// can see is a car nobody re-gates. The other half of [`garage`]'s partition
/// over the same latest-run-per-branch grouping, so a branch can never
/// be in both and no judged-or-not state falls between them.
/// Sorted by branch for a stable render.
pub fn limbo(gate_runs: &[(Job, Vec<Step>)], settled_branches: &[String]) -> Vec<LimboCar> {
    let mut out: Vec<LimboCar> = unsettled_latest(gate_runs, settled_branches)
        .into_iter()
        .filter_map(|(branch, g, steps)| {
            let verdict = gate_run_verdict(steps)?;
            matches!(verdict, "lost" | "unreadable" | "refused").then(|| LimboCar {
                branch: branch.to_string(),
                verdict: verdict.to_string(),
                since: opened_since(g),
                packet_id: g.id.to_string(),
                sha: sha_of(g),
            })
        })
        .collect();
    out.sort_by(|a, b| a.branch.cmp(&b.branch));
    out
}

/// Every metadata key the yard reads of a car: the branch and the names
/// it was re-railed off ([`settled_car_branches`]), and its siding
/// ([`landing::sidings`]). The yard's car read asks for these alone, so a
/// rule here that reads another key of a car must add it:
/// `the_yard_answers_the_same_from_the_cars_it_reads_and_the_whole_cars`.
pub const CAR_KEYS: [&str; 3] = ["branch", "rerail_origins", "delivery_channel"];

/// How many cars one statement of that read answers with. Each page of a
/// list sorts and counts every car again, and the yard keeps them all, so
/// it asks for them together (backlog aad6c5db). Past this many it turns a
/// page, as any list does.
pub const CARS_AT_ONCE: i64 = 10_000;

/// The branches [`garage`] and [`limbo`] drop because no car awaits
/// them any longer: a CLOSED car's own branch, whose work settled, and
/// every branch ANY car — open or closed — was re-railed off, named in
/// the `rerail_origins` provenance `boss rerail` records on the car
/// (`[{branch, head}]`, the shape boss-cli's train sweep already reads).
/// A car that moved off a name leaves nothing awaiting rework under it
/// the moment it moves. Until backlog 79d580a6 (2026-09-26) only
/// `branch` was read, so every re-railed car left its pre-rerail red in
/// the garage as a ghost — orient counted two reds awaiting rework when
/// one was real.
pub fn settled_car_branches(cars: &[Job]) -> Vec<String> {
    let own = cars
        .iter()
        .filter(|c| c.status == JobStatus::Closed)
        .filter_map(|c| meta_str(&c.metadata, "branch"));
    let origins = cars
        .iter()
        .filter_map(|c| c.metadata.get("rerail_origins").and_then(Value::as_array))
        .flatten()
        .filter_map(|o| meta_str(o, "branch"));
    own.chain(origins)
        .filter(|b| !b.is_empty())
        .map(str::to_string)
        .collect()
}

/// Whether no lane awaits anything of this gate-run, judged off the row
/// alone: it is closed, a car carries its branch (so it is no unparked
/// green) and that branch is settled (so [`garage`] and [`limbo`] drop
/// it). A run this answers `true` for can appear in no lane whatever its
/// steps say, so its steps need not be read.
///
/// Why it matters (backlog e150d1aa): a held run keeps its `hold` marker
/// for life, so the yard's held read is every run ever gated on hold —
/// 4502 on 2026-12-01, 2768 of them no train's — and each one's verdict
/// step carries the gate's whole receipt, 60-80 KB. Every status read and
/// every map tick fetched all of it, about 180 MB, to name the three
/// greens still held. Both branch words are asked, because the two
/// readers differ: the garage reads the row's own `branch`, the unparked
/// green its immutable source's. A row whose source cannot be read is no
/// unparked green; one that names no branch is kept.
///
/// These runs were also in the median gate duration. Without them it is
/// the recency window's, plus what still waits: 1958 s beside 2025 s.
pub fn awaits_nothing(
    gate_run: &Job,
    claimed: &std::collections::HashSet<&str>,
    settled: &std::collections::HashSet<&str>,
) -> bool {
    gate_run.status == JobStatus::Closed
        && meta_str(&gate_run.metadata, "branch").is_some_and(|b| settled.contains(b))
        && crate::gate_reservation::source_metadata(&gate_run.metadata).map_or(true, |source| {
            meta_str(source, "branch").is_some_and(|b| claimed.contains(b.trim()))
        })
}

/// The branches a closed run of which awaits nothing: settled, and
/// carried by a car once trimmed, as [`awaits_nothing`] asks of the
/// two sets. One list, so a query needs one bind and no copy of what
/// makes a branch settled or claimed. Sorted, each named once.
pub fn spent_branches(
    claimed: &std::collections::HashSet<&str>,
    settled: &std::collections::HashSet<&str>,
) -> Vec<String> {
    let mut spent: Vec<String> = settled
        .iter()
        .filter(|b| claimed.contains(b.trim()))
        .map(|b| b.to_string())
        .collect();
    spent.sort_unstable();
    spent
}

/// Whether the row alone shows, with no reading of its immutable source,
/// that the yard keeps nothing of this gate-run: the half of
/// [`stranded::is_train_gate`] and [`awaits_nothing`] a query can ask
/// (`JobFilter::unawaited_gate_runs`; backlog aad6c5db). `true` here
/// implies one of those two, so a read narrowed by it loses no run the
/// yard keeps. `false` decides nothing.
///
/// - A run with no `gate_submission` is its own source, so its
///   `train_gate` is the word [`stranded::is_train_gate`] reads. With
///   one, the source must first be proven bound, which is Rust's to do.
/// - A closed run on a spent branch awaits nothing when it is its own
///   source, or when its submission names the same branch: then a
///   readable source names a claimed branch, and an unreadable one is
///   no unparked green either.
///
/// The Postgres adapter spells this in SQL (`unawaited_gate_runs_sql`);
/// `held_gate_runs_pg.rs` holds the two equal over odd metadata.
pub fn unawaited_on_its_row(gate_run: &Job, spent: &[String]) -> bool {
    let metadata = &gate_run.metadata;
    let submission = metadata.get(crate::gate_reservation::SUBMISSION);
    let train_gate =
        submission.is_none() && metadata.get("train_gate").and_then(Value::as_bool) == Some(true);
    let settled = gate_run.status == JobStatus::Closed
        && meta_str(metadata, "branch").is_some_and(|b| {
            spent.iter().any(|s| s == b)
                && submission.is_none_or(|s| {
                    s.get("source")
                        .and_then(|source| meta_str(source, "branch"))
                        == Some(b)
                })
        });
    train_gate || settled
}

/// The latest gate-run per branch, minus the branches whose car has
/// settled — the one grouping [`garage`] and [`limbo`] both partition,
/// so the two cannot disagree about which run is a branch's current
/// state (CLAUDE.md §9a).
///
/// A branch whose car has SETTLED is not awaiting anything — the work
/// finished, by landing or by being dropped. Its last gate-run under
/// that name keeps its verdict forever, because a car fixed by
/// re-railing onto a fresh branch, or squash-merged and deleted, never
/// re-gates under the old name to clear it. Without this the garage
/// accumulates ghosts: on 2026-09-04 all three entries were landed work
/// (branches deleted from the forge, packets closed), which makes a
/// rework queue nobody can trust. A branch with NO car at all is kept —
/// a red never parks, so that is the ordinary case the garage exists for.
fn unsettled_latest<'a>(
    gate_runs: &'a [(Job, Vec<Step>)],
    settled_branches: &[String],
) -> Vec<(&'a str, &'a Job, &'a [Step])> {
    use std::collections::HashMap;
    // The instant a run opened: `metadata.opened_at` (RFC3339, stamped
    // by `boss gate`) when present, else the row's `opened_on` at
    // midnight. `opened_on` alone has DAY resolution, so two gates of
    // one branch on one day tied on it and the packet-id tiebreak — a
    // random UUID — chose between a morning red and an afternoon green
    // by luck: on 2026-09-05 feat/the-ci-host-check-is-live sat in the
    // garage after its second gate went green. The id still breaks a
    // true tie, so the order stays total.
    let opened_instant = |g: &Job| -> (chrono::NaiveDateTime, String) {
        let at = meta_str(&g.metadata, "opened_at")
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.naive_utc())
            .unwrap_or_else(|| g.opened_on.and_hms_opt(0, 0, 0).unwrap_or_default());
        (at, g.id.to_string())
    };
    let mut latest: HashMap<&str, (&Job, &[Step])> = HashMap::new();
    for (g, steps) in gate_runs {
        let Some(branch) = meta_str(&g.metadata, "branch").filter(|b| !b.is_empty()) else {
            continue;
        };
        if settled_branches.iter().any(|b| b == branch) {
            continue;
        }
        // A train's own gate-run (128b5496) is the TRAIN's verdict: it
        // renders on the train card and strikes the cars aboard. It is
        // no car awaiting rework (garage) and no car nobody judged
        // (limbo) — the held lane makes the same exclusion for a green.
        // Main's full gate is main's verdict the same way (77596188), and
        // a measurement's is a reading and no word on the change.
        if crate::stranded::is_train_gate(&g.metadata)
            || crate::full_gate_on_main::is_main_gate(&g.metadata)
            || crate::stranded::is_measurement(&g.metadata)
        {
            continue;
        }
        // A WITHDRAWN run was stood down before any pod existed (backlog
        // 8d7d0a2b): it said nothing about the branch, so it cannot
        // replace the run before it as the latest word, and alone it is
        // no car awaiting anything. Skipped here, where both lanes read,
        // rather than claimed by either.
        if gate_run_verdict(steps) == Some(WITHDRAWN_VERDICT) {
            continue;
        }
        match latest.get(branch) {
            Some((prev, _)) if opened_instant(prev) >= opened_instant(g) => {}
            _ => {
                latest.insert(branch, (g, steps.as_slice()));
            }
        }
    }
    latest
        .into_iter()
        // A branch whose LATEST run was retired as superseded — another
        // branch carrying the same work landed, verified by `boss gate
        // --retire` (backlog c9c48222) — awaits nothing, exactly as a
        // settled car's branch does. Judged on the latest run, not
        // skipped like a withdrawal: the retirement is about the
        // branch's work, so the red before it must not resurface, while
        // a newer run on the name is a fresh word and is read as one.
        // 14 of 17 reds in the garage on 2026-10-17 were this.
        .filter(|(_, (g, _))| {
            crate::stranded::marked(&g.metadata, crate::car_retire::SUPERSEDED_BY).is_none()
        })
        .map(|(branch, (g, steps))| (branch, g, steps))
        .collect()
}

/// What the conductor is doing, in its own record — and, crucially,
/// whether it has been heard from at all.
///
/// WHY THIS EXISTS. Every trouble signal on this board is written by
/// some component, and the conductor writes most of them. So when the
/// conductor stops, its failures render as HEALTH: on 2026-09-04 it was
/// dead for two and a half hours (a fresh pod lost the git credential
/// its `--global` config held) while the yard drew full docks, healthy
/// trains and live gates. Eleven distinct "the board said fine and it
/// was not" incidents in two days share this one shape — absence of a
/// trouble flag rendered as absence of trouble.
///
/// The fix is to make SILENCE a first-class reading rather than a gap.
/// The conductor already records every cadence firing — rule, verb,
/// instant, and (since the 2026-09-04 cooldown fix) its exit code — so
/// "when did it last act, and did that act succeed" is answerable from
/// the record without asking the conductor anything.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConductorHealth {
    /// When it last fired the rule this health is measured against.
    /// `None` means never — a conductor that has not acted in the
    /// window we keep, which is itself the loudest possible reading.
    pub last_seen: Option<String>,
    /// Minutes since `last_seen`. `None` when there is no firing or no
    /// clock: no reading, rather than a fabricated zero.
    pub silent_for_minutes: Option<i64>,
    /// The rule's OWN declared interval — the conductor's stated
    /// heartbeat, taken from the cadence registry rather than a
    /// constant here, so changing the cadence moves the expectation
    /// with it.
    pub expected_every_minutes: Option<i64>,
    /// True when silence has run past `SILENT_AFTER_INTERVALS` of that
    /// declared heartbeat. THE FIELD THE BOARD SHOULD DEFER TO: while
    /// this is true, every section whose truth the conductor writes is
    /// last-known-good, not current.
    pub silent: bool,
    /// The verb it last ran, and how that went. A conductor that is
    /// running but FAILING every pass looks identical to a healthy one
    /// unless the exit code is on the surface — 2026-09-04 again, where
    /// `rc=3` (preflight refusing) repeated for hours in a log nobody
    /// was reading.
    pub last_verb: Option<String>,
    pub last_rc: Option<i32>,
    /// WHY THE FIRING WAS NOT READ, when it was withheld from this
    /// caller (backlog d0058c92): its policy scope does not read every
    /// packet, and the heartbeat is the cadence record, which is not
    /// scoped by packet. `last_seen`, `silent_for_minutes` and `last_rc`
    /// are then nulls nobody read and `silent` is `false` — no claim
    /// either way — and this says so, so the block is never read as "no
    /// firing on record". Absent (not `null`) for a caller who reads
    /// every packet, so their payload is the one they always had.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withheld: Option<String>,
}

/// Why the conductor's heartbeat is not read for a caller whose scope
/// does not read every packet — [`ConductorHealth::withheld`].
pub const HEARTBEAT_WITHHELD: &str = "this caller's policy scope does not read every packet, \
                                      and the conductor's firing record is not scoped by \
                                      packet, so it is not read for it";

/// How many declared intervals of silence before the board stops
/// trusting what the conductor wrote. Two, not one: a single missed
/// tick is a slow pass or a restart, and crying wolf at every blip
/// trains an operator to ignore the signal — which is how the real
/// outage stayed invisible.
pub const SILENT_AFTER_INTERVALS: i64 = 2;

/// Read the conductor's liveness from its own firing record.
///
/// Pure, so the decision is testable without a database or a clock.
/// Every unknown stays unknown: no firing, or no clock, yields `None`
/// readings and `silent: false` — because "I cannot tell" must not be
/// dressed up as either health or alarm.
pub fn conductor_health(
    last_fired_at: Option<chrono::DateTime<chrono::Utc>>,
    last_verb: Option<&str>,
    last_rc: Option<i32>,
    expected_every_minutes: Option<i64>,
    now: Option<chrono::DateTime<chrono::Utc>>,
) -> ConductorHealth {
    let silent_for = last_fired_at
        .zip(now)
        .map(|(f, n)| (n - f).num_minutes().max(0));
    let silent = match (silent_for, expected_every_minutes) {
        (Some(mins), Some(every)) if every > 0 => mins > every * SILENT_AFTER_INTERVALS,
        _ => false,
    };
    ConductorHealth {
        last_seen: last_fired_at.map(|t| t.to_rfc3339()),
        silent_for_minutes: silent_for,
        expected_every_minutes,
        silent,
        last_verb: last_verb.map(str::to_string),
        last_rc,
        withheld: None,
    }
}

/// The conductor block for a caller the firing record is withheld from
/// (backlog d0058c92): the declared heartbeat — a registry fact, the
/// same for every reader — and nothing read off a firing. `last_verb`
/// is null too: it names the verb the conductor last RAN, which is a
/// firing's fact even where the rule row spells it.
pub fn conductor_withheld(expected_every_minutes: Option<i64>) -> ConductorHealth {
    ConductorHealth {
        withheld: Some(HEARTBEAT_WITHHELD.to_string()),
        ..conductor_health(None, None, None, expected_every_minutes, None)
    }
}

/// The whole yard status — the one payload the surface renders. Every
/// field is a function of the inputs; nothing is fetched here, so the
/// assembly is testable without a database. The HTTP handler reads the
/// rows and calls this.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct YardStatus {
    #[serde(default)]
    pub gate_queue_supervision: Value,
    /// Open pr-trains, each with where it sits and (if stuck) why.
    pub trains: Vec<TrainStatus>,
    /// Parked cars ready to board.
    pub dock: Vec<DockCar>,
    /// Release-phase cars and their recorded release, holds or re-gates.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub release_phase: Vec<DockReleaseRow>,
    /// The boarding predicate, from the live cadence rows.
    pub boarding: BoardingPredicate,
    /// The last few closed trains, newest first, with outcome + journey.
    pub recent: Vec<RecentTrain>,
    /// Green gate-runs no car claims — cheap stranded signal.
    pub stranded: Vec<StrandedGreen>,
    /// Green gate-runs an operator HELD off the dock on purpose, with
    /// the reason — the other half of the stranded predicate, so a
    /// deliberate hold never reads as a forgotten green. Absent on an
    /// older payload → empty.
    #[serde(default)]
    pub held: Vec<HeldGreen>,
    /// Cars standing ON the dock that cannot board — an operator wrote a
    /// `hold` on the review step — with the reason and how long they have
    /// been there. A SIBLING of `held`, not a member of it: see
    /// [`HeldCar`] for why the two lanes stay apart. Absent on an older
    /// payload → empty. Without this lane a held car matched no station
    /// and so appeared nowhere at all, which is the defect class
    /// CLAUDE.md §Diagnosis calls "a troubled packet must look troubled".
    #[serde(default)]
    pub held_cars: Vec<HeldCar>,
    /// The parallel gate slots: capacity (from the policy) + the cars
    /// occupying them right now.
    pub gates: Gates,
    /// Cars whose latest gate-run is red — waiting for rework.
    pub garage: Vec<GaragedCar>,
    /// Reds the garage does not count because the item each was built
    /// for has closed — shown apart, with the item and its close
    /// ([`garage_and_settled`], backlog 730c3985). Absent on an older
    /// payload → empty.
    #[serde(default)]
    pub settled_reds: Vec<SettledRed>,
    /// Cars whose latest gate-run was never judged — the gate exit.
    /// Absent on an older payload → empty.
    #[serde(default)]
    pub limbo: Vec<LimboCar>,
    /// The alarm thresholds the yard enforces, from the delivery policy.
    pub policy: PolicyThresholds,
    /// The arrivals sidings: one row per boarded car of every merged
    /// train on the board (open ones first, then the recent arrivals),
    /// each judged on ITS channel's live evidence — a config car on the
    /// cluster converge packet, an infra car on the host converges, a
    /// software car on the train's converged step (design c6bd173e,
    /// car 3; [`crate::landing`]). Absent on an older payload → empty,
    /// and the floor then reads "landed" the way it did before the lane.
    #[serde(default)]
    pub sidings: Vec<landing::SidingCar>,
}

/// How many trains the handler's recent-tail read fetches. The in-flight
/// read is NOT cut at it: it pages to the total (`list_every`), because
/// one window of open trains with the total dropped hid the rest
/// (backlog 5d96c12d). Named here, beside `RECENT_LIMIT`, so the tests
/// that pin both reads seed exactly one window rather than a second
/// copy of this number (CLAUDE.md §9a).
pub const TRAIN_WINDOW: i64 = 60;

/// How many gate-runs the handler's RECENCY read fetches — the slots,
/// the garage, limbo and the stranded lane read the newest this many.
/// Named here, beside `TRAIN_WINDOW`, for the same reason: the test
/// that pins what the window must NOT hide
/// (`a_held_green_older_than_the_window_is_still_named_by_the_held_lane`)
/// seeds exactly one window plus one rather than a second copy of this
/// number. Measured 2026-09-15: 891 gate-runs on record, 112 in the
/// last two days, so this window is about half a busy day — which is
/// why a held green is read by its HOLD, never by its place in here.
pub const GATE_RUN_WINDOW: i64 = 60;

/// WHICH SLICE OF THE RECORD THE PAYLOAD READ (review ab677408 of car
/// 7b37efdf, backlog 544984e5). `/api/yard/status` serves each caller the
/// packets its READ_JOB scope admits, and a scoped dock is read from the
/// station row exactly as a full one is, so `dock_source` cannot tell them
/// apart. `read_scope` does: [`READ_SCOPE_ALL`] when the translated scope
/// reads every packet (`JobScope::All`), [`READ_SCOPE_SCOPED`] otherwise.
/// A count read off a lane — `boss dispatch`'s held pile — is a fact about
/// the yard only under `all`; under `scoped` it is a fact about a slice.
/// Named once here so the handler that writes it and the CLI that reads it
/// cannot spell it two ways (CLAUDE.md §9a).
pub const READ_SCOPE_KEY: &str = "read_scope";
/// [`READ_SCOPE_KEY`]'s value for a caller whose scope reads every packet.
pub const READ_SCOPE_ALL: &str = "all";
/// [`READ_SCOPE_KEY`]'s value for a caller served only its own slice.
pub const READ_SCOPE_SCOPED: &str = "scoped";

/// How many recent trains the status carries. Enough to read a trend in
/// arrivals/cancellations without turning the surface into a history log
/// — the terminal report owns the long view.
pub const RECENT_LIMIT: usize = 8;

/// Everything [`build_status`] reads, named.
///
/// It used to be eleven positional parameters under an
/// `#[allow(clippy::too_many_arguments)]`, two adjacent pairs of which
/// had the SAME type — `car_branches` / `settled_car_branches` are both
/// `&[String]`, `open_trains` / `closed_trains` / `gate_runs` are all
/// `&[(Job, Vec<Step>)]` — so a transposed argument compiled silently
/// and would have put the garage's rows in the stranded lane. An
/// `#[allow]` on an eleven-argument function is a smell; a struct with
/// named fields removes the class of bug and makes the next reading the
/// payload needs free to add. `Default` is the empty yard a denied
/// reader gets, and lets a test name only the lane it is about.
#[derive(Debug, Clone, Default)]
pub struct YardInputs<'a> {
    /// Open pr-train Jobs with their steps. Only those still before their
    /// merge count as the track hold (`holds_the_track`).
    pub open_trains: &'a [(Job, Vec<Step>)],
    /// Recently-closed pr-train Jobs with their steps, already ordered
    /// newest-first by the caller (the adapter orders by `opened_on
    /// desc`, which for a batch of same-day trains is close enough; the
    /// terminal report owns precise cycle stats).
    pub closed_trains: &'a [(Job, Vec<Step>)],
    /// The cars standing on the loading dock, with their steps — the
    /// HOLD is a fact about the review step, so the dock cannot be read
    /// from Jobs alone. [`dock_lanes`] splits these into the parked lane
    /// and the held lane; the caller's job is to decide membership, not
    /// boardability.
    pub dock_cars: &'a [(Job, Vec<Step>)],
    /// The active cadence rows.
    pub rules: &'a [CadenceRuleRow],
    /// The board rules' last firings — the depth rule's, which the
    /// cooldown hold is read from, and the clock rule's; the newest of
    /// the two is the last board.
    pub board_firings: BoardFirings<'a>,
    /// The active delivery policy, if any.
    pub policy: Option<&'a DeliveryPolicyRow>,
    /// The `bays` of the active `gates` equipment station — the gate
    /// capacity, drawn as slots (item 0a78f8f8). `None` when the row
    /// could not be read: the slots are then the compiled fallback
    /// [`crate::stations::COMPILED_GATE_BAYS`], the bound a gate obeys
    /// against a dark registry.
    pub gate_bays: Option<i32>,
    /// Recent gate-runs with their steps — the stranded/held/garage/limbo
    /// lanes, and the gate slots.
    pub gate_runs: &'a [(Job, Vec<Step>)],
    /// Original server receipts; unavailable receipts never become client-time order.
    pub gate_acceptances: &'a [crate::conditional_metadata::Receipt],
    /// Branches a car claims — the stranded cross-ref.
    pub car_branches: &'a [String],
    /// Branches whose car reached a terminal; the garage drops these,
    /// since settled work is not awaiting rework.
    pub settled_car_branches: &'a [String],
    /// The packets the garage reds' park items name ([`garage_item_ids`]),
    /// as this caller's scope reads them. A red whose item is closed here
    /// moves to `settled_reds`; one whose item is missing here (unread,
    /// out of scope) stays in the garage. Empty: every red is rework.
    pub red_items: &'a [Job],
    /// pr-train Jobs whose outcome is `arrived`, the population every
    /// in-flight train's ETA is measured against. A SEPARATE read from
    /// `closed_trains` on purpose: the recent window is overwhelmingly
    /// refused boards (696 of 1,014 pr-trains on record are cancelled,
    /// and only ONE of the 40 most recent had arrived), so the arrived
    /// population has to be narrowed in the query. Steps are not needed —
    /// every timing is in the Job's own metadata.
    pub arrived_trains: &'a [Job],
    /// The clock instant. `None` asserts no trouble rather than inventing
    /// a reading, and keeps wall-clock out of the read-model.
    pub now: Option<chrono::DateTime<chrono::Utc>>,
    /// The ship-a-change window the handler already reads for
    /// `car_branches` — the sidings lane looks a train's `boarded_jobs`
    /// up in it for each car's `delivery_channel`. A boarded car outside
    /// it gets no row rather than a guessed siding. The handler reads
    /// them with [`CAR_KEYS`] alone of their metadata.
    pub cars: &'a [Job],
    /// The converge packets each channel's landing is read from — the
    /// newest [`landing::CONVERGE_WINDOW`] of the cluster converge and of
    /// each host converge, with their steps (the evidence is on the `run`
    /// step). Empty when unread: every row then says `unread`, never
    /// "converging".
    pub converges: &'a [(Job, Vec<Step>)],
}

/// Assemble the full status from the rows the handler fetched, asserting
/// every read ANSWERED — see [`build_status_for`] for a caller whose
/// reads did not.
pub fn build_status(inputs: YardInputs<'_>) -> YardStatus {
    build_status_for(inputs, Reading::Read, BoardingReadings::default())
}

/// Assemble the full status, stating which of the handler's reads
/// answered.
///
/// `dock_reading` is whether the `loading-dock` station row could be read
/// (52fed017): when it could not — no station registry wired, or the
/// read failed — `inputs.dock_cars` is empty as an ADMISSION, not as a
/// count of zero, and passing that as [`Reading::Read`] is what made the
/// payload say "I could not read the dock" and "the dock has nothing in
/// it" at once (efe6ef10). `boarding` says the same about the two
/// cadence reads (31783deb).
///
/// The readings stay ARGUMENTS rather than [`YardInputs`] fields because
/// they are facts about the handler's pass, not rows: folded in, the
/// firing's three states (read-and-fired, read-and-never-fired, unread)
/// would need a nested `Option<Option<_>>`, and `YardInputs::default()`
/// — the denied reader's well-formed empty yard — would have to mean
/// "every read failed" to stay honest about the rest.
pub fn build_status_for(
    inputs: YardInputs<'_>,
    dock_reading: Reading,
    boarding_readings: BoardingReadings,
) -> YardStatus {
    let YardInputs {
        open_trains,
        closed_trains,
        dock_cars,
        rules,
        board_firings,
        policy,
        gate_bays,
        gate_runs,
        gate_acceptances,
        car_branches,
        settled_car_branches,
        red_items,
        arrived_trains,
        now,
        cars,
        converges,
    } = inputs;
    // The instant a train must have completed SOMETHING after, or it is
    // standing still. Computed once so train_status stays a pure
    // comparison, and only when the policy declares a window.
    // Both derivations below follow one rule: no clock means no claim.
    // A caller without a clock (the denied-reader's empty status) gets a
    // status that asserts no trouble rather than inventing a reading —
    // and this keeps wall-clock out of the read-model entirely, which is
    // what `no-wallclock` protects (sim runs must not see real time).
    let stall_before = now
        .zip(policy.map(|p| p.stall_hours).filter(|h| *h > 0))
        .map(|(n, h)| n - chrono::Duration::hours(i64::from(h)));
    // What the arrived population measured, once: the sort happens here
    // rather than per train, and every train on the board is measured
    // against the same history.
    let eta = eta_basis(arrived_trains);
    let trains = open_trains
        .iter()
        .map(|(j, s)| train_status(j, s, stall_before, &eta, now))
        .collect();
    // The dock in its two lanes. The DEPTH that fires a train is the
    // parked lane alone: a held car is standing there and will not board,
    // and counting it fires a train it declines to join — the empty
    // windows that made arrival rate unreadable (f4baea39). The
    // conductor's `parked_ready` has always excluded it; this is the
    // read-model agreeing with the loop that actually boards.
    let (dock, held_cars) = dock_lanes(dock_cars);
    // The track: open trains still before their merge. A merged train
    // waiting to deploy or converge is rendered as such above and holds
    // nothing — the next consist merges on top of it.
    let on_track = open_trains
        .iter()
        .filter(|(_, s)| holds_the_track(s))
        .count();
    // The depth is the parked lane's length only when the dock was read.
    // Unread, it is no number at all — see [`Reading`].
    // (No handler withholds the dock — it is read within the caller's
    // scope — but a withheld dock would be no number either.)
    let dock_depth = match dock_reading {
        Reading::Read => Some(dock.len()),
        Reading::Unread | Reading::Withheld => None,
    };
    let boarding = boarding_predicate(
        rules,
        dock_depth,
        board_firings,
        on_track,
        now,
        boarding_readings,
    );
    let recent = closed_trains
        .iter()
        .take(RECENT_LIMIT)
        .map(|(j, s)| recent_train(j, s))
        .collect();
    // Gate capacity is the `gates` equipment station's `bays` — the
    // number `boss gate` enforces, drawn as slots here so the two never
    // drift (item 0a78f8f8; it was the delivery policy's
    // `gate_max_concurrent` until that key was dropped). No row → the
    // one compiled fallback, so the page shows the same bound a gate
    // would obey with an unreachable registry.
    let capacity = gate_bays.unwrap_or(crate::stations::COMPILED_GATE_BAYS);
    // The sidings: the open trains (a merged one past its image roll
    // may already have a config car landed), then the recent arrivals
    // the board draws — the same `RECENT_LIMIT` tail `recent` lists, so
    // a wagon on the arrivals board has a row to be judged by.
    let sidings = landing::sidings(
        open_trains.iter().chain(
            closed_trains
                .iter()
                .filter(|(j, s)| outcome_of(j, s) == "arrived")
                .take(RECENT_LIMIT),
        ),
        cars,
        converges,
    );
    let gates = gates_with_acceptances(gate_runs, capacity, now, gate_acceptances);
    let gates = Gates {
        floor: gate_floor(policy, gate_runs, &gates.queued),
        ..gates
    };
    let (garage, settled_reds) = garage_and_settled(gate_runs, settled_car_branches, red_items);
    YardStatus {
        gate_queue_supervision: crate::gate_queue_observation::unknown(
            "resident supervision has not been read",
        ),
        trains,
        dock,
        release_phase: Vec::new(),
        boarding,
        recent,
        stranded: stranded_greens(gate_runs, car_branches),
        held: held_greens(gate_runs, car_branches),
        held_cars,
        gates,
        garage,
        settled_reds,
        limbo: limbo(gate_runs, settled_car_branches),
        policy: policy_thresholds(policy),
        sidings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_core::job::{Job, JobStatus, Priority, Step, StepStatus, Subject};
    use serde_json::json;

    fn train(_steps: Vec<Step>, metadata: Value) -> Job {
        Job {
            id: Default::default(),
            kind: "pr-train".into(),
            workflow_version: 16,
            subject: Subject::new("custom", "train/x"),
            title: "train x".into(),
            owner_id: "emp-david".into(),
            status: JobStatus::Open,
            priority: Priority::Standard,
            opened_on: chrono::NaiveDate::from_ymd_opt(2026, 9, 3).unwrap(),
            opened_at: None,
            due_on: None,
            closed_on: None,
            metadata,
            tags: vec![],
            partition: boss_core::partition::Partition::Real,
        }
    }

    fn at(s: &str) -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339(s)
            .unwrap()
            .with_timezone(&chrono::Utc)
    }

    #[test]
    fn boarding_trouble_uses_the_opening_instant_without_a_step_stamp() {
        let opened = at("2026-10-09T09:21:24.500Z");
        let now = at("2026-10-09T09:31:24.500Z");
        let mut job = train(vec![], json!({"opened_at": "2026-10-09T09:00:00Z"}));
        job.opened_at = Some(opened);
        let steps = [step(
            "scheduled",
            "Schedule a PR train",
            StepStatus::Completed,
            json!({}),
        )];
        let boarding_block = |job: &Job, now| {
            serde_json::to_value(train_status(job, &steps, None, &no_history(), Some(now)).block)
                .unwrap()
        };
        assert_eq!(
            boarding_block(&job, now - chrono::Duration::milliseconds(1)),
            Value::Null
        );
        assert_eq!(
            boarding_block(&job, now),
            json!({"kind": "pre-pr-stalled", "since": opened.to_rfc3339()})
        );
        job.opened_at = None;
        assert_eq!(
            boarding_block(&job, now),
            json!({"kind": "pre-pr-stalled", "since": at("2026-10-09T09:00:00Z").to_rfc3339()})
        );
        job.metadata = json!({});
        assert_eq!(boarding_block(&job, now), Value::Null);

        job.opened_at = Some(opened);
        job.metadata["pre_pr_stalled_since"] = json!(opened.to_rfc3339());
        let pr = done("pr", "Open the batched PR", "2026-10-09T09:31:24.500Z");
        assert_eq!(
            train_status(&job, &[pr], None, &no_history(), Some(now)).block,
            None
        );
        let skipped_pr = step("pr", "Open the batched PR", StepStatus::Skipped, json!({}));
        assert_eq!(
            train_status(&job, &[skipped_pr], None, &no_history(), Some(now)).block,
            None
        );
        job.status = JobStatus::Closed;
        assert_eq!(boarding_block(&job, now), Value::Null);
    }

    /// 2026-09-04: the conductor died at 17:16 and the yard drew full
    /// docks and healthy trains for two and a half hours. Silence has to
    /// be a reading, not a gap.
    #[test]
    fn a_silent_conductor_reads_as_silent() {
        let fired = at("2026-09-04T17:16:00Z");
        // 20-minute heartbeat, 2h39m of silence: well past 2 intervals.
        let h = conductor_health(
            Some(fired),
            Some("reconcile"),
            Some(0),
            Some(20),
            Some(at("2026-09-04T19:55:00Z")),
        );
        assert!(h.silent, "2h39m against a 20m heartbeat must read silent");
        assert_eq!(h.silent_for_minutes, Some(159));
        assert_eq!(h.expected_every_minutes, Some(20));

        // One missed tick is a slow pass or a restart, not an outage —
        // crying wolf at every blip is how the real one gets ignored.
        let h = conductor_health(
            Some(fired),
            Some("reconcile"),
            Some(0),
            Some(20),
            Some(at("2026-09-04T17:41:00Z")),
        );
        assert!(!h.silent, "25m against a 20m heartbeat is one slow tick");
    }

    /// A conductor that RUNS but fails every pass looks identical to a
    /// healthy one unless its exit code is on the surface. rc=3 was the
    /// preflight refusing, repeating for hours in a log nobody read.
    #[test]
    fn a_failing_conductor_carries_its_exit_code() {
        let h = conductor_health(
            Some(at("2026-09-04T19:40:00Z")),
            Some("reconcile"),
            Some(3),
            Some(20),
            Some(at("2026-09-04T19:45:00Z")),
        );
        assert!(
            !h.silent,
            "it is running — the trouble is the rc, not silence"
        );
        assert_eq!(h.last_rc, Some(3));
        assert_eq!(h.last_verb.as_deref(), Some("reconcile"));
    }

    /// "I cannot tell" must not be dressed up as health OR as alarm.
    #[test]
    fn no_firing_and_no_clock_assert_nothing() {
        let none = conductor_health(None, None, None, Some(20), Some(at("2026-09-04T19:00:00Z")));
        assert_eq!(none.last_seen, None);
        assert_eq!(none.silent_for_minutes, None);
        assert!(!none.silent, "never-seen is not a silence measurement");

        let no_clock = conductor_health(
            Some(at("2026-09-04T17:16:00Z")),
            Some("reconcile"),
            Some(0),
            Some(20),
            None,
        );
        assert_eq!(no_clock.silent_for_minutes, None);
        assert!(!no_clock.silent);

        // No declared heartbeat: nothing to measure against.
        let no_rule = conductor_health(
            Some(at("2026-09-04T10:00:00Z")),
            Some("reconcile"),
            Some(0),
            None,
            Some(at("2026-09-04T19:00:00Z")),
        );
        assert_eq!(no_rule.silent_for_minutes, Some(540));
        assert!(
            !no_rule.silent,
            "9h of silence, but no declared interval to call it late"
        );
    }

    /// A fixed instant for status assembly in tests. Never the wall
    /// clock: `no-wallclock` forbids it, and a test that reads real time
    /// is a test that changes answer overnight.
    fn fixed_now() -> Option<chrono::DateTime<chrono::Utc>> {
        Some(
            chrono::DateTime::parse_from_rfc3339("2026-09-04T12:00:00Z")
                .unwrap()
                .with_timezone(&chrono::Utc),
        )
    }

    fn step(slug: &str, title: &str, status: StepStatus, metadata: Value) -> Step {
        let mut s = Step::new(Default::default(), "task", title, 0);
        s.spec_slug = Some(slug.into());
        s.status = status;
        s.metadata = metadata;
        s
    }

    fn done(slug: &str, title: &str, at: &str) -> Step {
        step(
            slug,
            title,
            StepStatus::Completed,
            json!({ "completed_at": at }),
        )
    }

    /// The basis a test that is not exercising the ETA passes: no
    /// arrival history read, so every train reads "no estimate" with a
    /// stated reason — the honest value, not a stand-in number.
    fn no_history() -> EtaBasis {
        EtaBasis::Thin {
            arrivals: 0,
            measurable: 0,
        }
    }

    fn rule(basis: &str) -> CadenceRuleRow {
        CadenceRuleRow {
            name: "r".into(),
            verb: "run".into(),
            basis: basis.into(),
            every_minutes: None,
            at_times: None,
            min_dock_depth: None,
            cooldown_minutes: None,
            cadence: None,
            anchor_date: None,
            business_calendar: None,
        }
    }

    // ---- where it stands ----

    /// Train 47391bfc, 2026-09-23 07:21Z: CI completed, `merged` READY,
    /// main had not moved — and the place it stood read "DEPARTED —
    /// merged into main", which the operator took as done (648a68a9).
    /// The title stays; the step's own status rides beside it, so the
    /// name cannot be read as the fact it names.
    #[test]
    fn a_step_the_train_stands_at_carries_its_status_beside_its_title() {
        let claimed = vec![step(
            "converged",
            "In transit — cluster converged",
            StepStatus::Active,
            json!({}),
        )];
        assert_eq!(
            at_step(&json!({}), &claimed).as_deref(),
            Some("In transit — cluster converged (active, not yet done)")
        );
    }

    /// The shape trains f7bd1e9d and 02801b05 had on 2026-09-24: `ci`
    /// completed `failing` with `CI / web` named, `merged` READY. The
    /// fix above (648a68a9) still printed "DEPARTED — merged into main
    /// (ready, not yet done)" for a train that could never depart, while
    /// main had not moved (a2d4d842). A train at its merge is spelled
    /// from the step it COMPLETED and the verdict that step holds.
    fn at_the_merge(ci: Value) -> Vec<Step> {
        let mut ci_md = ci;
        ci_md["completed_at"] = json!("2026-09-24T17:20:32Z");
        vec![
            step(
                "ci",
                "Yard inspection — CI verdict",
                StepStatus::Completed,
                ci_md,
            ),
            step(
                "merged",
                "DEPARTED — merged into main",
                StepStatus::Ready,
                json!({}),
            ),
            step(
                "deployed",
                "In transit — deployed to the playground",
                StepStatus::Pending,
                json!({}),
            ),
        ]
    }

    #[test]
    fn a_red_train_at_its_merge_reads_red_and_never_departed() {
        let steps = at_the_merge(json!({
            "result": "failing",
            "forge_result": "failing",
            "checks": "CI / build-image (pull_request):SUCCESS, CI / locomotive (pull_request):SUCCESS, \
                       CI / web (pull_request):FAILURE, CI / reclaim (pull_request):SUCCESS",
            "train_gate": "train gate: running",
        }));
        let at = at_step(&json!({}), &steps).unwrap();
        assert_eq!(
            at,
            "CI verdict RED (CI / web (pull_request) failed) — not merged"
        );
        assert!(!at.contains("DEPARTED") && !at.contains("merged into main"));
    }

    #[test]
    fn a_red_gate_under_a_green_forge_is_named_as_the_train_gate() {
        let steps = at_the_merge(json!({
            "result": "failing",
            "forge_result": "green",
            "checks": "CI / web (pull_request):SUCCESS",
            "train_gate": "train gate: RED — the cars aboard are struck unless every failure lies in a file no car changed",
        }));
        assert_eq!(
            at_step(&json!({}), &steps).as_deref(),
            Some("CI verdict RED (train gate failed) — not merged")
        );
    }

    #[test]
    fn a_green_train_at_its_merge_says_it_has_not_merged_yet() {
        let steps = at_the_merge(json!({"result": "green", "checks": "CI / web:SUCCESS"}));
        assert_eq!(
            at_step(&json!({}), &steps).as_deref(),
            Some("CI verdict green — not merged yet")
        );
    }

    /// The `ci` step is frozen at its first verdict; the conductor keeps
    /// the moving one on the job as `ci_verdict_latest`. The label reads
    /// the live one, the way the yard's lamp should.
    #[test]
    fn the_label_reads_the_live_verdict_over_the_frozen_one() {
        let steps = at_the_merge(json!({"result": "failing", "checks": "CI / web:FAILURE"}));
        assert_eq!(
            at_step(&json!({"ci_verdict_latest": "green"}), &steps).as_deref(),
            Some("CI verdict green — not merged yet")
        );
        assert_eq!(
            at_step(&json!({"ci_verdict_latest": "aborted"}), &steps).as_deref(),
            Some("CI verdict aborted — not merged")
        );
    }

    /// The one phrase every renderer of "where a packet stands" shares —
    /// `boss orient` calls it on raw JSON, so it takes the status word.
    #[test]
    fn standing_at_names_the_status_word_it_was_handed() {
        assert_eq!(
            standing_at("Train arrived", "ready"),
            "Train arrived (ready, not yet done)"
        );
    }

    // ---- phase ----

    #[test]
    fn a_fresh_train_is_boarding() {
        let steps = vec![step(
            "collect",
            "Collect what is ready to board",
            StepStatus::Ready,
            json!({}),
        )];
        assert_eq!(phase_of(&steps), TrainPhase::Boarding);
    }

    #[test]
    fn pr_open_without_a_ci_verdict_is_awaiting_ci() {
        let steps = vec![
            done(
                "collect",
                "Collect what is ready to board",
                "2026-09-03T06:00:00Z",
            ),
            done("pr", "Open the batched PR", "2026-09-03T06:05:00Z"),
            step("ci", "CI verdict", StepStatus::Active, json!({})),
        ];
        assert_eq!(phase_of(&steps), TrainPhase::AwaitingCi);
    }

    #[test]
    fn ci_done_but_unmerged_is_awaiting_merge() {
        let steps = vec![
            done("pr", "Open the batched PR", "2026-09-03T06:05:00Z"),
            done("ci", "CI verdict", "2026-09-03T06:40:00Z"),
            step("merged", "Merged into main", StepStatus::Ready, json!({})),
        ];
        assert_eq!(phase_of(&steps), TrainPhase::AwaitingMerge);
    }

    #[test]
    fn merged_but_undeployed_is_deploying() {
        let steps = vec![
            done("merged", "Merged into main", "2026-09-03T06:45:00Z"),
            step(
                "deployed",
                "Deployed to the playground",
                StepStatus::Ready,
                json!({}),
            ),
        ];
        assert_eq!(phase_of(&steps), TrainPhase::Deploying);
    }

    #[test]
    fn deployed_but_unconverged_is_converging() {
        let steps = vec![
            done(
                "deployed",
                "Deployed to the playground",
                "2026-09-03T06:50:00Z",
            ),
            step(
                "converged",
                "Cluster converged",
                StepStatus::Ready,
                json!({}),
            ),
        ];
        assert_eq!(phase_of(&steps), TrainPhase::Converging);
    }

    #[test]
    fn a_preconverged_train_with_no_converged_step_arrives_at_deploy() {
        // Older in-flight trains pinned to a pre-converged workflow have
        // no `converged` step; its absence is that version's finish
        // line, not a stuck train.
        let steps = vec![done(
            "deployed",
            "Deployed to the playground",
            "2026-09-03T06:50:00Z",
        )];
        assert_eq!(phase_of(&steps), TrainPhase::Arrived);
    }

    #[test]
    fn converged_done_is_arrived() {
        let steps = vec![
            done(
                "deployed",
                "Deployed to the playground",
                "2026-09-03T06:50:00Z",
            ),
            done("converged", "Cluster converged", "2026-09-03T07:10:00Z"),
        ];
        assert_eq!(phase_of(&steps), TrainPhase::Arrived);
    }

    #[test]
    fn find_step_falls_back_to_title_when_slug_is_absent() {
        // A step materialized before spec_slug existed is addressed by
        // title — the conductor's own fallback.
        let mut s = step(
            "",
            "Deployed to the playground",
            StepStatus::Ready,
            json!({}),
        );
        s.spec_slug = None;
        assert!(find_step(&[s], &DEPLOYED).is_some());
    }

    // ---- the buried block reason ----

    #[test]
    fn a_blocked_deploy_surfaces_its_reason_and_since() {
        // The 2026-09-02 incident: the reason was in the step metadata
        // and read by nobody. The status payload names it.
        let steps = vec![
            done("merged", "Merged into main", "2026-09-03T06:45:00Z"),
            step(
                "deployed",
                "Deployed to the playground",
                StepStatus::Ready,
                json!({
                    "deploy_blocked": "deploy tree busy (branch=main, dirty=True) — will retry",
                    "deploy_blocked_since": "2026-09-03T06:46:00Z",
                }),
            ),
        ];
        let job = train(vec![], json!({}));
        let ts = train_status(&job, &steps, None, &no_history(), None);
        assert_eq!(ts.phase, TrainPhase::Deploying);
        assert_eq!(
            ts.block,
            Some(TrainBlock::DeployBlocked {
                reason: "deploy tree busy (branch=main, dirty=True) — will retry".into(),
                since: Some("2026-09-03T06:46:00Z".into()),
            })
        );
    }

    #[test]
    fn a_completed_deploy_clears_the_block_even_with_stale_keys() {
        // deploy_blocked keys are not erased on success; a completed
        // deploy step means the block is history.
        let steps = vec![step(
            "deployed",
            "Deployed to the playground",
            StepStatus::Completed,
            json!({
                "completed_at": "2026-09-03T06:50:00Z",
                "deploy_blocked": "old reason",
                "deploy_blocked_since": "2026-09-03T06:46:00Z",
            }),
        )];
        let job = train(vec![], json!({}));
        assert_eq!(
            block_of(&job, &steps, TrainPhase::Converging, None, None),
            None
        );
    }

    #[test]
    fn a_red_ci_before_the_merge_is_a_block_naming_the_check() {
        let steps = vec![
            done("pr", "Open the batched PR", "2026-09-03T06:05:00Z"),
            step(
                "ci",
                "CI verdict",
                StepStatus::Completed,
                json!({
                    "completed_at": "2026-09-03T06:40:00Z",
                    "result": "failing",
                    "checks": "test:FAILURE, build:SUCCESS",
                }),
            ),
            step("merged", "Merged into main", StepStatus::Ready, json!({})),
        ];
        let job = train(vec![], json!({}));
        let ts = train_status(&job, &steps, None, &no_history(), None);
        assert_eq!(
            ts.block,
            Some(TrainBlock::CiRed {
                checks: Some("test:FAILURE, build:SUCCESS".into())
            })
        );
        assert_eq!(ts.ci_result.as_deref(), Some("failing"));
    }

    #[test]
    fn a_red_ci_after_the_merge_is_history_not_a_block() {
        // Post-merge the content has landed; the red lamp is history.
        let steps = vec![
            done("pr", "Open the batched PR", "2026-09-03T06:05:00Z"),
            step(
                "ci",
                "CI verdict",
                StepStatus::Completed,
                json!({ "result": "failing" }),
            ),
            done("merged", "Merged into main", "2026-09-03T06:45:00Z"),
            step(
                "deployed",
                "Deployed to the playground",
                StepStatus::Ready,
                json!({}),
            ),
        ];
        let job = train(vec![], json!({}));
        assert_eq!(
            block_of(&job, &steps, TrainPhase::Deploying, None, None),
            None
        );
    }

    #[test]
    fn converge_overdue_is_read_from_the_job_latch() {
        let steps = vec![
            done(
                "deployed",
                "Deployed to the playground",
                "2026-09-03T06:50:00Z",
            ),
            step(
                "converged",
                "Cluster converged",
                StepStatus::Ready,
                json!({}),
            ),
        ];
        let job = train(vec![], json!({ "converge_alarm_filed": true }));
        assert_eq!(
            block_of(&job, &steps, TrainPhase::Converging, None, None),
            Some(TrainBlock::ConvergeOverdue)
        );
        // Also accepts the string form older writes used.
        let job2 = train(vec![], json!({ "converge_alarm_filed": "true" }));
        assert_eq!(
            block_of(&job2, &steps, TrainPhase::Converging, None, None),
            Some(TrainBlock::ConvergeOverdue)
        );
    }

    #[test]
    fn a_stalled_train_surfaces_its_stamp() {
        let steps = vec![step(
            "pr",
            "Open the batched PR",
            StepStatus::Ready,
            json!({}),
        )];
        let job = train(vec![], json!({ "stalled_since": "2026-09-03T00:00:00Z" }));
        assert_eq!(
            block_of(&job, &steps, TrainPhase::Boarding, None, None),
            Some(TrainBlock::Stalled {
                since: "2026-09-03T00:00:00Z".into()
            })
        );
    }

    #[test]
    fn a_deploy_block_wins_over_a_coarser_latch() {
        // Both present: the specific, recently-buried deploy reason is
        // the one an operator needs first.
        let steps = vec![
            done("merged", "Merged into main", "2026-09-03T06:45:00Z"),
            step(
                "deployed",
                "Deployed to the playground",
                StepStatus::Ready,
                json!({ "deploy_blocked": "tree busy", "deploy_blocked_since": "2026-09-03T06:46:00Z" }),
            ),
        ];
        let job = train(vec![], json!({ "stalled_since": "2026-09-03T00:00:00Z" }));
        assert!(matches!(
            block_of(&job, &steps, TrainPhase::Deploying, None, None),
            Some(TrainBlock::DeployBlocked { .. })
        ));
    }

    #[test]
    fn a_healthy_train_has_no_block() {
        let steps = vec![
            done("merged", "Merged into main", "2026-09-03T06:45:00Z"),
            step(
                "deployed",
                "Deployed to the playground",
                StepStatus::Active,
                json!({}),
            ),
        ];
        let job = train(vec![], json!({}));
        assert_eq!(
            train_status(&job, &steps, None, &no_history(), None).block,
            None
        );
    }

    // ---- boarding predicate, from live rules ----

    #[test]
    fn the_boarding_predicate_reads_the_depth_and_clock_rules() {
        let mut depth = rule("queue-depth");
        depth.min_dock_depth = Some(4);
        depth.cooldown_minutes = Some(120);
        let mut clock = rule("clock");
        clock.at_times = Some(json!(["06:00", "18:00"]));
        let rules = vec![depth, clock];

        let p = boarding_predicate(
            &rules,
            Some(2),
            BoardFirings::default(),
            0,
            None,
            BoardingReadings::default(),
        );
        assert_eq!(p.dock_threshold, Some(4));
        assert_eq!(p.cooldown_minutes, Some(120));
        assert_eq!(p.at_times, vec!["06:00", "18:00"]);
        assert_eq!(p.dock_depth, Some(2));
        assert_eq!(p.threshold_met, Some(false));
        assert!(p.summary.contains("4 parked cars"));
        // The cooldown is the DEPTH rule's own pacing, and the sentence
        // says whose it is: "between boards" read as a property of the
        // track, and two trains boarded 16 min apart under a stated 45
        // (43fb424f — one on the 18:05 clock window, one on the depth
        // rule, each paced by its own firing history).
        assert!(
            p.summary
                .contains("4 parked cars (min 120 min between depth-rule boards)"),
            "{}",
            p.summary
        );
        assert!(p.summary.contains("06:00 / 18:00 UTC"));
        assert!(p.summary.contains("2 car(s) parked now"));
        assert!(p.summary.contains("below the dock threshold"));
    }

    #[test]
    fn the_predicate_reports_the_threshold_met_when_the_dock_is_deep() {
        let mut depth = rule("queue-depth");
        depth.min_dock_depth = Some(4);
        let p = boarding_predicate(
            &[depth],
            Some(5),
            BoardFirings::default(),
            0,
            None,
            BoardingReadings::default(),
        );
        assert_eq!(p.threshold_met, Some(true));
        assert!(p.summary.contains("the dock threshold is met"));
    }

    /// efe6ef10: with the station row unreadable the handler has no dock
    /// at all, and the depth used to arrive here as a zero — so the
    /// payload said "I could not read the dock" and "0 car(s) parked now
    /// — below the dock threshold" at once. The second is the sentence an
    /// operator or a verb acts on. 61085a9e measured the same shape from
    /// the reader's side.
    #[test]
    fn an_unread_dock_says_the_depth_is_unknown_rather_than_zero() {
        let mut depth = rule("queue-depth");
        depth.min_dock_depth = Some(4);
        let p = boarding_predicate(
            &[depth],
            None,
            BoardFirings::default(),
            0,
            None,
            BoardingReadings::default(),
        );
        assert_eq!(p.dock_depth, None, "a depth nobody read is not a depth");
        assert_eq!(
            p.threshold_met, None,
            "the threshold question has no answer without a depth"
        );
        // The operator-facing line, pinned whole. The threshold IS
        // configured, so the unanswered question is named rather than
        // silently dropped — saying nothing would read as "the threshold
        // does not apply".
        assert_eq!(
            p.summary,
            "Boards at 4 parked cars; the dock depth could not be read \
             — so the threshold cannot be evaluated."
        );
        assert!(!p.summary.contains("car(s) parked"), "{}", p.summary);
    }

    /// The threshold is still unanswerable when the dock is unread AND no
    /// depth rule exists — but for the other reason, and the sentence
    /// must not imply a dock reading it never took.
    #[test]
    fn an_unread_dock_with_no_cadence_still_says_so_rather_than_zero() {
        let p = boarding_predicate(
            &[],
            None,
            BoardFirings::default(),
            0,
            None,
            BoardingReadings::default(),
        );
        assert_eq!(p.dock_depth, None);
        assert!(
            p.summary.contains("No boarding cadence is configured"),
            "{}",
            p.summary
        );
        assert!(p.summary.contains(DEPTH_UNREAD), "{}", p.summary);
        assert!(!p.summary.contains("0 car(s) parked"), "{}", p.summary);
    }

    /// The wire shape, pinned: `null`, never `0` and never absent. A
    /// reader that coerces it to zero has reproduced the defect one layer
    /// out, which is why the TS parser keeps it `number | null`.
    #[test]
    fn an_unread_depth_rides_the_wire_as_null_never_zero() {
        let mut depth = rule("queue-depth");
        depth.min_dock_depth = Some(4);
        let v = serde_json::to_value(boarding_predicate(
            &[depth],
            None,
            BoardFirings::default(),
            0,
            None,
            BoardingReadings::default(),
        ))
        .unwrap();
        assert!(v["dock_depth"].is_null(), "{v}");
        assert!(v["threshold_met"].is_null(), "{v}");
        assert_ne!(v["dock_depth"], 0, "{v}");
        assert_ne!(v["threshold_met"], false, "{v}");
    }

    /// A read dock of zero is still a COUNT, and must keep saying so —
    /// the distinction the whole change exists to make.
    #[test]
    fn a_read_but_empty_dock_still_reports_a_depth_of_zero() {
        let mut depth = rule("queue-depth");
        depth.min_dock_depth = Some(4);
        let p = boarding_predicate(
            &[depth],
            Some(0),
            BoardFirings::default(),
            0,
            None,
            BoardingReadings::default(),
        );
        assert_eq!(p.dock_depth, Some(0));
        assert_eq!(p.threshold_met, Some(false));
        assert!(p.summary.contains("0 car(s) parked now"), "{}", p.summary);
        assert!(
            p.summary.contains("below the dock threshold"),
            "{}",
            p.summary
        );
    }

    #[test]
    fn no_cadence_rules_reads_as_no_configured_cadence_not_a_fake_schedule() {
        let p = boarding_predicate(
            &[],
            Some(3),
            BoardFirings::default(),
            0,
            None,
            BoardingReadings::default(),
        );
        assert_eq!(p.dock_threshold, None);
        assert_eq!(p.threshold_met, None);
        assert!(p.at_times.is_empty());
        assert!(p.summary.contains("No boarding cadence is configured"));
        assert!(p.summary.contains("3 car(s) parked"));
    }

    #[test]
    fn a_malformed_at_times_degrades_to_the_string_entries_only() {
        let mut clock = rule("clock");
        clock.at_times = Some(json!(["06:00", 18, null]));
        let p = boarding_predicate(
            &[clock],
            Some(0),
            BoardFirings::default(),
            0,
            None,
            BoardingReadings::default(),
        );
        assert_eq!(p.at_times, vec!["06:00"]);
    }

    // ---- the boarding hold: why it is not boarding, from the conductor's facts ----

    fn board_rule(threshold: i32, cooldown: i32) -> CadenceRuleRow {
        let mut r = rule("queue-depth");
        r.name = "train-board-on-dock-depth".into();
        r.verb = "board".into();
        r.min_dock_depth = Some(threshold);
        r.cooldown_minutes = Some(cooldown);
        r
    }

    fn fired(at_rfc3339: &str, rc: Option<i32>) -> LastFiring {
        LastFiring {
            firing_id: "f".into(),
            fired_at: at(at_rfc3339),
            rc,
            observations: None,
            board_decision: None,
        }
    }

    // ---- the board's own recorded decision (backlog 96f02540) ----

    /// Every refusal the conductor's board can journal, one of each.
    fn every_refusal() -> Vec<crate::board_decision::NoDeparture> {
        use crate::board_decision::NoDeparture;
        vec![
            NoDeparture::TrackOccupied {
                occupant: "train/20260928-0240".into(),
            },
            NoDeparture::HostShort {
                reason: "forge: 3.1 GB free".into(),
            },
            NoDeparture::NothingParked,
            NoDeparture::AllConflicted {
                branches: "fix/a, fix/b".into(),
            },
            NoDeparture::ConsistRefused {
                reason: "consist check refused — x".into(),
                cars: 2,
            },
            NoDeparture::HeldOnEdges {
                cars: "aaaaaaaa".into(),
                needs_human: String::new(),
            },
            NoDeparture::HeldOnEdges {
                cars: "aaaaaaaa, cccccccc".into(),
                needs_human: "cccccccc".into(),
            },
        ]
    }

    /// THE EQUALITY PIN (backlog 96f02540). Whatever the board decided on
    /// its last tick, the yard's `held_because` is that decision's own
    /// sentence — the conductor's journal line verbatim — never "boards on
    /// the next tick". Measured 2026-09-28: the board refused every tick
    /// from 02:42Z with seven cars parked while `boss orient` printed
    /// "train-board due now — nothing holds it". Here: depth 7 over a
    /// threshold of 1, the track clear, and the idle firing (rc -2) that
    /// released the cooldown — the three facts this block used to stop at.
    #[test]
    fn the_yard_states_the_boards_own_refusal_word_for_word() {
        use crate::board_decision::BoardDecision;
        for refusal in every_refusal() {
            let decision = BoardDecision::from(&refusal);
            let last = LastFiring {
                observations: None,
                board_decision: Some(decision.clone()),
                ..fired("2026-09-28T02:47:55Z", Some(-2))
            };
            let h = boarding_hold(
                &[board_rule(1, 30)],
                BoardFirings {
                    depth: Some(&last),
                    clock: None,
                },
                Some(7),
                0,
                Some(at("2026-09-28T02:48:30Z")),
                BoardingReadings::default(),
            );
            assert_eq!(
                h.held_because,
                decision.refusal(),
                "the yard's hold IS the board's decision: {refusal:?}"
            );
            assert!(
                h.next_board.contains(&decision.line()) && h.next_board.contains("02:47Z"),
                "the sentence names the refusal and the tick that made it: {}",
                h.next_board
            );
            assert_eq!(
                h.cooldown_remaining_minutes, None,
                "an idle board released it"
            );
        }
    }

    /// A board that DEPARTED a train states no refusal, and neither does a
    /// firing still in flight or one recorded before the decision existed:
    /// the departure says what it said before 96f02540, and the firing in
    /// flight says it is boarding (5b392fd4), never a refusal.
    #[test]
    fn a_departure_or_an_unrecorded_tick_states_no_refusal() {
        use crate::board_decision::BoardDecision;
        let now = Some(at("2026-09-28T02:48:30Z"));
        let boarded = LastFiring {
            observations: None,
            board_decision: Some(BoardDecision::Boarded { cars: 3 }),
            ..fired("2026-09-28T01:00:00Z", Some(0))
        };
        for last in [boarded, fired("2026-09-28T02:47:55Z", None)] {
            let h = boarding_hold(
                &[board_rule(1, 30)],
                BoardFirings {
                    depth: Some(&last),
                    clock: None,
                },
                Some(7),
                0,
                now,
                BoardingReadings::default(),
            );
            if last.rc.is_none() {
                // In flight: named as the board it is, and the cooldown
                // holds, as it always has.
                assert!(
                    h.held_because
                        .is_some_and(|w| w.starts_with("boarding in progress since 02:47Z"))
                );
                assert_eq!(h.cooldown_remaining_minutes, Some(30));
            } else {
                assert_eq!(h.held_because, None);
                assert_eq!(h.next_board, "boards on the next tick");
            }
        }
    }

    /// A cadence hold comes first: the board does not even fire while the
    /// track is held or the cooldown runs, so a refusal it recorded before
    /// is not what holds the dock now.
    #[test]
    fn a_cadence_hold_outranks_the_boards_last_refusal() {
        use crate::board_decision::{BoardDecision, NoDeparture};
        let last = LastFiring {
            observations: None,
            board_decision: Some(BoardDecision::from(&NoDeparture::NothingParked)),
            ..fired("2026-09-28T02:47:55Z", Some(-2))
        };
        let h = boarding_hold(
            &[board_rule(1, 30)],
            BoardFirings {
                depth: Some(&last),
                clock: None,
            },
            Some(7),
            1,
            Some(at("2026-09-28T02:48:30Z")),
            BoardingReadings::default(),
        );
        assert_eq!(
            h.held_because.as_deref(),
            Some("track occupied (1 open train)")
        );
    }

    /// 2026-09-07, twice: a threshold-met dock, no board, and the only
    /// answer was in the conductor's journal — "45-min cooldown, N left".
    #[test]
    fn a_recent_board_holds_the_dock_for_the_minutes_left_in_the_cooldown() {
        let last = fired("2026-09-07T20:00:00Z", Some(0));
        let h = boarding_hold(
            &[board_rule(4, 45)],
            BoardFirings {
                depth: Some(&last),
                clock: None,
            },
            Some(5),
            0,
            Some(at("2026-09-07T20:33:30Z")),
            BoardingReadings::default(),
        );
        assert_eq!(h.held_because.as_deref(), Some("cooldown — 12 min left"));
        assert_eq!(h.cooldown_remaining_minutes, Some(12));
        assert_eq!(h.last_board_at, Some(at("2026-09-07T20:00:00Z")));
        assert_eq!(
            h.next_board,
            "boards on the next tick once the cooldown clears (12 min)"
        );
    }

    /// 43fb424f, measured 2026-09-14: train 33eaad45 boarded at 18:06:11
    /// on the 18:05 clock window and train d078acd2 at 18:22:09 on the
    /// depth rule, 16 min apart under a stated 45-min minimum — because
    /// the conductor paces each rule on ITS OWN last firing, and the yard
    /// read `last_board_at` from the depth rule alone, so the clock board
    /// never appeared (at 18:06 it still showed 17:26:57). The reading
    /// now keeps the two apart: the last board is the newest firing of
    /// ANY board rule, the cooldown is measured on the depth rule's, and
    /// the block names whose cooldown it is.
    #[test]
    fn a_clock_window_board_is_the_last_board_but_never_the_cooldown() {
        let depth = fired("2026-09-14T17:26:57Z", Some(0));
        let clock = fired("2026-09-14T18:06:11Z", Some(0));
        let h = boarding_hold(
            &[board_rule(3, 45)],
            BoardFirings {
                depth: Some(&depth),
                clock: Some(&clock),
            },
            Some(5),
            0,
            Some(at("2026-09-14T18:10:00Z")),
            BoardingReadings::default(),
        );
        // The track's last board is the clock window's, 4 min ago …
        assert_eq!(h.last_board_at, Some(at("2026-09-14T18:06:11Z")));
        // … and the cooldown is the depth rule's: 45 − 43 = 2 min left of
        // ITS window, not 41 min of the clock board's.
        assert_eq!(h.cooldown_remaining_minutes, Some(2));
        assert_eq!(h.held_because.as_deref(), Some("cooldown — 2 min left"));
        assert_eq!(
            h.cooldown_rule.as_deref(),
            Some("train-board-on-dock-depth")
        );
    }

    /// The other order: a depth board newer than the clock board is both
    /// the last board and the cooldown's basis.
    #[test]
    fn a_depth_board_newer_than_the_clock_board_is_the_last_board() {
        let depth = fired("2026-09-14T18:22:09Z", Some(0));
        let clock = fired("2026-09-14T18:06:11Z", Some(0));
        let h = boarding_hold(
            &[board_rule(3, 45)],
            BoardFirings {
                depth: Some(&depth),
                clock: Some(&clock),
            },
            Some(5),
            0,
            Some(at("2026-09-14T18:30:00Z")),
            BoardingReadings::default(),
        );
        assert_eq!(h.last_board_at, Some(at("2026-09-14T18:22:09Z")));
        // 7 min 51 s elapsed reads as 7 whole minutes: 45 − 7.
        assert_eq!(h.cooldown_remaining_minutes, Some(38));
    }

    #[test]
    fn a_board_that_boarded_nothing_releases_the_cooldown() {
        // The conductor's own release rule (`due_window`): a failed board
        // (rc 1) or an idle one (IDLE_BOARD_RC, -2) has nothing to re-fire
        // against, so it holds nothing — but it is still the last board.
        let now = Some(at("2026-09-07T20:05:00Z"));
        for rc in [1, -2] {
            let last = fired("2026-09-07T20:00:00Z", Some(rc));
            let h = boarding_hold(
                &[board_rule(4, 45)],
                BoardFirings {
                    depth: Some(&last),
                    clock: None,
                },
                Some(5),
                0,
                now,
                BoardingReadings::default(),
            );
            assert_eq!(h.held_because, None, "rc={rc}");
            assert_eq!(h.cooldown_remaining_minutes, None, "rc={rc}");
            assert_eq!(h.last_board_at, Some(at("2026-09-07T20:00:00Z")));
            assert_eq!(h.next_board, "boards on the next tick");
        }
    }

    /// Backlog 5b392fd4, measured 2026-09-26: the board fired 19:42:02
    /// and its train packet opened 19:43:15, and for those 73 seconds the
    /// yard read "cooldown — 30 min left" beside no train — a board that
    /// produced nothing and spent the cooldown, which sent the operator
    /// on an investigation. A firing with no outcome, young enough to be
    /// running and with nothing yet on the track, is named as the board
    /// it is. The cooldown minutes are kept exactly as before: no outcome
    /// still HOLDS the depth rule (`cooldown_released`), and this only
    /// changes the sentence.
    #[test]
    fn a_board_with_no_outcome_yet_reads_as_boarding_in_progress() {
        let last = fired("2026-09-26T19:42:02Z", None);
        let firings = BoardFirings {
            depth: Some(&last),
            clock: None,
        };
        let now = Some(at("2026-09-26T19:43:00Z"));
        let h = boarding_hold(
            &[board_rule(1, 30)],
            firings,
            Some(3),
            0,
            now,
            BoardingReadings::default(),
        );
        assert_eq!(
            h.held_because.as_deref(),
            Some("boarding in progress since 19:42Z (no outcome recorded yet)")
        );
        assert_eq!(
            h.next_board,
            "when the board in progress records its outcome"
        );
        assert_eq!(h.cooldown_remaining_minutes, Some(30), "the hold is kept");
        assert_eq!(h.last_board_at, Some(last.fired_at));
        assert!(h.board_in_progress);

        // Its train on the track: the track hold names it, as always.
        let h = boarding_hold(
            &[board_rule(1, 30)],
            firings,
            Some(3),
            1,
            now,
            BoardingReadings::default(),
        );
        assert_eq!(
            h.held_because.as_deref(),
            Some("track occupied (1 open train)")
        );
        assert!(!h.board_in_progress);

        // An unread firing says nothing about progress: no reading, no claim.
        let h = boarding_hold(
            &[board_rule(1, 30)],
            firings,
            Some(3),
            0,
            now,
            BoardingReadings {
                last_board: Reading::Unread,
                ..BoardingReadings::default()
            },
        );
        assert!(
            !h.held_because
                .as_deref()
                .is_some_and(|w| w.starts_with("boarding in progress")),
            "{h:?}"
        );
    }

    /// The clock rule's board is a board too: its firing in flight is
    /// named while the depth rule's older, finished one paces nothing new.
    #[test]
    fn a_clock_board_with_no_outcome_yet_reads_as_boarding_in_progress() {
        let depth = fired("2026-09-28T01:00:00Z", Some(0));
        let clock = fired("2026-09-28T06:05:40Z", None);
        let h = boarding_hold(
            &[board_rule(1, 30), clock_rule_row()],
            BoardFirings {
                depth: Some(&depth),
                clock: Some(&clock),
            },
            Some(4),
            0,
            Some(at("2026-09-28T06:06:30Z")),
            BoardingReadings::default(),
        );
        assert_eq!(
            h.held_because.as_deref(),
            Some("boarding in progress since 06:05Z (no outcome recorded yet)")
        );
        assert_eq!(h.cooldown_remaining_minutes, None);
        assert_eq!(h.last_board_at, Some(clock.fired_at));
    }

    #[test]
    fn a_board_with_no_outcome_yet_still_holds() {
        // rc == None is in flight, not released: re-firing under it would
        // double-board, so the conductor holds, and so does the reading.
        // Past the in-progress ceiling it is a claim a restart cut off
        // (a940e83b) rather than a board still running, so the yard says
        // only the cooldown it holds, as it did before 5b392fd4.
        let last = fired("2026-09-07T20:00:00Z", None);
        let h = boarding_hold(
            &[board_rule(4, 45)],
            BoardFirings {
                depth: Some(&last),
                clock: None,
            },
            Some(5),
            0,
            Some(at("2026-09-07T20:20:00Z")),
            BoardingReadings::default(),
        );
        assert_eq!(h.held_because.as_deref(), Some("cooldown — 25 min left"));
        assert_eq!(h.cooldown_remaining_minutes, Some(25));
        assert!(!h.board_in_progress);
    }

    #[test]
    fn an_elapsed_cooldown_holds_nothing() {
        let last = fired("2026-09-07T19:00:00Z", Some(0));
        let h = boarding_hold(
            &[board_rule(4, 45)],
            BoardFirings {
                depth: Some(&last),
                clock: None,
            },
            Some(5),
            0,
            Some(at("2026-09-07T20:00:00Z")),
            BoardingReadings::default(),
        );
        assert_eq!(h.held_because, None);
        assert_eq!(h.cooldown_remaining_minutes, None);
        assert_eq!(h.last_board_at, Some(at("2026-09-07T19:00:00Z")));
        assert_eq!(h.next_board, "boards on the next tick");
    }

    #[test]
    fn a_shallow_dock_is_held_below_threshold() {
        let h = boarding_hold(
            &[board_rule(4, 45)],
            BoardFirings::default(),
            Some(2),
            0,
            Some(at("2026-09-07T20:00:00Z")),
            BoardingReadings::default(),
        );
        assert_eq!(
            h.held_because.as_deref(),
            Some("below threshold (depth 2 of 4)")
        );
        assert_eq!(h.cooldown_remaining_minutes, None);
        assert_eq!(h.last_board_at, None);
        assert_eq!(
            h.next_board,
            "boards on the next tick once the dock reaches 4"
        );
    }

    #[test]
    fn an_open_train_holds_every_departure_first() {
        // Single-track railway: a train on the main holds a departure
        // whatever the dock says, so the track is named before the
        // cooldown or the depth — and the sentence names all three.
        let last = fired("2026-09-07T20:00:00Z", Some(0));
        let now = Some(at("2026-09-07T20:10:00Z"));
        let h = boarding_hold(
            &[board_rule(4, 45)],
            BoardFirings {
                depth: Some(&last),
                clock: None,
            },
            Some(2),
            2,
            now,
            BoardingReadings::default(),
        );
        assert_eq!(
            h.held_because.as_deref(),
            Some("track occupied (2 open trains)")
        );
        assert_eq!(h.cooldown_remaining_minutes, Some(35));
        assert_eq!(
            h.next_board,
            "boards on the next tick once the track clears and the cooldown clears (35 min) \
             and the dock reaches 4"
        );
        let one = boarding_hold(
            &[board_rule(4, 45)],
            BoardFirings::default(),
            Some(5),
            1,
            now,
            BoardingReadings::default(),
        );
        assert_eq!(
            one.held_because.as_deref(),
            Some("track occupied (1 open train)")
        );
        assert_eq!(
            one.next_board,
            "boards on the next tick once the track clears"
        );
    }

    /// Twin of boss-cli `track_tests::a_merged_train_waiting_to_converge_does_not_hold_the_track`
    /// — the conductor reads the same rule off the API's JSON.
    #[test]
    fn a_merged_train_waiting_to_converge_does_not_hold_the_track() {
        // 2026-09-07 (f3796323), twice: a merged train whose sha bricked
        // its boot sat at `converged`, and the board said the fix-forward
        // car was held by the track — the very train it would have
        // converged. Merged content is on main; the next consist merges
        // on top and converges it by ancestry. A CONVERGING train must
        // not also read as a track hold.
        let converging = vec![
            done("merged", "Merged into main", "2026-09-07T20:00:00Z"),
            done(
                "deployed",
                "Deployed to the playground",
                "2026-09-07T20:05:00Z",
            ),
            step(
                "converged",
                "Cluster converged",
                StepStatus::Ready,
                json!({}),
            ),
        ];
        let open = vec![(train(vec![], json!({})), converging)];
        let dock: Vec<(Job, Vec<Step>)> = (0..5)
            .map(|i| {
                let mut car = train(vec![], json!({ "branch": format!("fix/{i}") }));
                car.kind = "ship-a-change".into();
                (car, vec![])
            })
            .collect();
        let rules = vec![board_rule(4, 45)];

        let status = build_status(YardInputs {
            open_trains: &open,
            dock_cars: &dock,
            rules: &rules,
            now: fixed_now(),
            ..Default::default()
        });
        assert_eq!(status.trains[0].phase, TrainPhase::Converging);
        assert_eq!(status.boarding.hold.held_because, None);
        assert_eq!(status.boarding.hold.next_board, "boards on the next tick");
    }

    /// Twin of boss-cli `track_tests::the_pre_merge_train_is_named_when_a_merged_one_is_also_open`.
    #[test]
    fn only_the_pre_merge_train_counts_as_the_track() {
        // Two open trains: one converging (merged), one still awaiting
        // its merge. The track is held by exactly one — the count says
        // so, not "2 open trains".
        let converging = vec![
            done("merged", "Merged into main", "2026-09-07T20:00:00Z"),
            done(
                "deployed",
                "Deployed to the playground",
                "2026-09-07T20:05:00Z",
            ),
            step(
                "converged",
                "Cluster converged",
                StepStatus::Ready,
                json!({}),
            ),
        ];
        let pre_merge = vec![
            done(
                "collect",
                "Collect what is ready to board",
                "2026-09-07T20:30:00Z",
            ),
            done("pr", "Open the batched PR", "2026-09-07T20:31:00Z"),
            step("ci", "CI verdict", StepStatus::Ready, json!({})),
            step("merged", "Merged into main", StepStatus::Ready, json!({})),
        ];
        let open = vec![
            (train(vec![], json!({})), converging),
            (train(vec![], json!({})), pre_merge),
        ];
        let dock: Vec<(Job, Vec<Step>)> = (0..5)
            .map(|i| {
                let mut car = train(vec![], json!({ "branch": format!("fix/{i}") }));
                car.kind = "ship-a-change".into();
                (car, vec![])
            })
            .collect();
        let rules = vec![board_rule(4, 45)];

        let status = build_status(YardInputs {
            open_trains: &open,
            dock_cars: &dock,
            rules: &rules,
            now: fixed_now(),
            ..Default::default()
        });
        assert_eq!(
            status.boarding.hold.held_because.as_deref(),
            Some("track occupied (1 open train)")
        );
    }

    /// The clock rule as the live registry holds it (`train-window`,
    /// verb `run`, `at_times` 06:05 / 18:05). No depth, no cooldown —
    /// which is the whole point of it.
    fn clock_rule_row() -> CadenceRuleRow {
        let mut r = rule("clock");
        r.name = "train-window".into();
        r.at_times = Some(json!(["06:05", "18:05"]));
        r
    }

    /// 634a475b: a clock row is a boarding trigger only if its verb
    /// departs a train. A `basis=clock` row that opens a packet at a time
    /// of day must not be described as "Boards at …".
    #[test]
    fn a_clock_row_that_departs_no_train_is_not_a_boarding_trigger() {
        let mut opens_a_packet = clock_rule_row();
        opens_a_packet.name = "protocol-retro-window".into();
        opens_a_packet.verb = "open:protocol-retro".into();
        assert!(clock_rule(&[opens_a_packet.clone()]).is_none());
        // The real train-window (verb `run`) still is one, and is found
        // past a non-boarding clock row.
        let rows = [opens_a_packet, clock_rule_row()];
        let found = clock_rule(&rows).expect("train-window");
        assert_eq!(found.name, "train-window");
    }

    /// 2026-09-10 18:04:47Z this field read "boards on the next tick once
    /// the cooldown clears (16 min)" and a train boarded at 18:06:00Z on
    /// the 18:05 clock window — wrong by fifteen minutes.
    ///
    /// The conductor evaluates each cadence row against ITS OWN last
    /// firing (`cadence::last_firing(&rule.name)`, inside the per-rule
    /// loop), and `cooldown_minutes` is a field of the queue-depth basis
    /// alone — `due_window` reads it only in that arm. A clock rule
    /// therefore never waits out the depth rule's cooldown, so naming
    /// only the cooldown states a delay the system never promised.
    #[test]
    fn a_clock_window_boards_through_the_depth_rules_cooldown() {
        let last = fired("2026-09-07T20:00:00Z", Some(0));
        let h = boarding_hold(
            &[board_rule(4, 45), clock_rule_row()],
            BoardFirings {
                depth: Some(&last),
                clock: None,
            },
            Some(5),
            0,
            Some(at("2026-09-07T20:10:00Z")),
            BoardingReadings::default(),
        );
        // The hold itself is unchanged: the DEPTH rule is cooling.
        assert_eq!(h.held_because.as_deref(), Some("cooldown — 35 min left"));
        assert_eq!(h.cooldown_remaining_minutes, Some(35));
        assert_eq!(
            h.next_board,
            "boards on the next tick once the cooldown clears (35 min) \
             — or sooner at a scheduled clock window, which the cooldown does not hold"
        );
        // Still no time of day. The conductor boards at its next TICK
        // after an elapsed window, not at the window, so an hour here
        // would swap one false promise for another.
        assert!(!h.next_board.contains(':'), "{}", h.next_board);
    }

    #[test]
    fn the_clock_exemption_names_every_depth_only_hold() {
        // Track + cooldown + depth. The clock rule is bound by the track
        // and by neither of the others, so it can still board before the
        // sentence's full set clears, and both exemptions are named.
        let last = fired("2026-09-07T20:00:00Z", Some(0));
        let h = boarding_hold(
            &[board_rule(4, 45), clock_rule_row()],
            BoardFirings {
                depth: Some(&last),
                clock: None,
            },
            Some(2),
            1,
            Some(at("2026-09-07T20:10:00Z")),
            BoardingReadings::default(),
        );
        assert_eq!(
            h.next_board,
            "boards on the next tick once the track clears and the cooldown clears (35 min) \
             and the dock reaches 4 — or sooner at a scheduled clock window, which neither \
             the cooldown nor the dock threshold holds"
        );
        assert!(!h.next_board.contains(':'), "{}", h.next_board);
    }

    #[test]
    fn the_track_holds_the_clock_rule_too_so_it_buys_no_exemption() {
        // `decide` gates EVERY departing verb on the open-train count
        // before it claims a window — `train-window`'s `run` included. A
        // dock held only by the track has nothing that boards sooner,
        // and saying otherwise would be this same defect mirrored.
        let h = boarding_hold(
            &[board_rule(4, 45), clock_rule_row()],
            BoardFirings::default(),
            Some(5),
            1,
            Some(at("2026-09-07T20:10:00Z")),
            BoardingReadings::default(),
        );
        assert_eq!(
            h.next_board,
            "boards on the next tick once the track clears"
        );
    }

    #[test]
    fn the_cooldown_outranks_the_depth() {
        let last = fired("2026-09-07T20:00:00Z", Some(0));
        let h = boarding_hold(
            &[board_rule(4, 45)],
            BoardFirings {
                depth: Some(&last),
                clock: None,
            },
            Some(2),
            0,
            Some(at("2026-09-07T20:10:00Z")),
            BoardingReadings::default(),
        );
        assert_eq!(h.held_because.as_deref(), Some("cooldown — 35 min left"));
        assert_eq!(
            h.next_board,
            "boards on the next tick once the cooldown clears (35 min) and the dock reaches 4"
        );
    }

    #[test]
    fn a_clear_dock_boards_on_the_next_tick_never_at_a_time() {
        let h = boarding_hold(
            &[board_rule(4, 45)],
            BoardFirings::default(),
            Some(4),
            0,
            Some(at("2026-09-07T20:10:00Z")),
            BoardingReadings::default(),
        );
        assert_eq!(h.held_because, None);
        assert_eq!(h.cooldown_remaining_minutes, None);
        assert_eq!(h.next_board, "boards on the next tick");
        // The depth rule has no clock; a time of day here would be invented.
        assert!(!h.next_board.contains(':'), "{}", h.next_board);
    }

    /// The hold half of efe6ef10. With the depth unread the sentence must
    /// refuse BOTH promises: "boards on the next tick" (it may well be
    /// below the threshold) and "once the dock reaches N" (it may already
    /// be past it). Same refusal as 44576594's clock clause.
    #[test]
    fn an_unread_dock_will_not_promise_a_board_nor_a_threshold_it_cannot_check() {
        let h = boarding_hold(
            &[board_rule(4, 45)],
            BoardFirings::default(),
            None,
            0,
            Some(at("2026-09-07T20:10:00Z")),
            BoardingReadings::default(),
        );
        assert_eq!(
            h.next_board,
            "cannot say — the dock depth could not be read, \
             so the 4-car threshold cannot be evaluated"
        );
        assert_eq!(
            h.held_because.as_deref(),
            Some("the dock depth could not be read — the 4-car threshold cannot be evaluated")
        );
        assert_ne!(h.next_board, "boards on the next tick");
        assert!(h.next_board.contains(DEPTH_UNREAD), "{}", h.next_board);
        assert!(
            !h.next_board.contains("the dock reaches"),
            "{}",
            h.next_board
        );
        // The depth rule has no clock; a time of day here would be
        // invented — the deliberate invariant, held on the new arm too.
        assert!(!h.next_board.contains(':'), "{}", h.next_board);
        // The hold slot carries the admission, not a `None` that reads as
        // a go-ahead, and never the below-threshold verdict it cannot
        // reach.
        let why = h.held_because.as_deref().unwrap_or("");
        assert!(why.contains(DEPTH_UNREAD), "{why}");
        assert!(!why.contains("below threshold"), "{why}");
    }

    /// The track and the cooldown are read from facts that owe the dock
    /// row nothing, so an unread dock must not swallow them — a verdict
    /// that names nothing is the defect class this block was built for.
    #[test]
    fn an_unread_dock_still_names_the_holds_it_can_read() {
        let last = fired("2026-09-07T20:00:00Z", Some(0));
        let h = boarding_hold(
            &[board_rule(4, 45)],
            BoardFirings {
                depth: Some(&last),
                clock: None,
            },
            None,
            1,
            Some(at("2026-09-07T20:10:00Z")),
            BoardingReadings::default(),
        );
        // The conductor's order still decides which one is THE hold.
        assert_eq!(
            h.held_because.as_deref(),
            Some("track occupied (1 open train)")
        );
        assert_eq!(h.cooldown_remaining_minutes, Some(35));
        assert_eq!(
            h.next_board,
            "cannot say — held by track occupied (1 open train) and cooldown — 35 min left, \
             and the dock depth could not be read, so the 4-car threshold cannot be evaluated"
        );
        assert!(!h.next_board.contains(':'), "{}", h.next_board);
    }

    /// A clock rule never reads `min_dock_depth`, so it boards through an
    /// unread dock — and a sentence that stopped at "cannot say" would
    /// hide a board that IS scheduled (the 2026-09-10 18:04 overstatement,
    /// one state further out). Still a window, never an hour.
    #[test]
    fn an_unread_dock_still_says_a_clock_window_boards_regardless() {
        let mut clock = rule("clock");
        clock.at_times = Some(json!(["06:00", "18:00"]));
        let h = boarding_hold(
            &[board_rule(4, 45), clock],
            BoardFirings::default(),
            None,
            0,
            Some(at("2026-09-07T20:10:00Z")),
            BoardingReadings::default(),
        );
        assert_eq!(
            h.next_board,
            "cannot say — the dock depth could not be read, \
             so the 4-car threshold cannot be evaluated \
             — a scheduled clock window boards regardless of the dock depth"
        );
        // The window is named, the hour never is — `at_times` holds
        // "06:00" and "18:00" and neither reaches the sentence.
        assert!(!h.next_board.contains(':'), "{}", h.next_board);
    }

    #[test]
    fn no_depth_rule_says_so_rather_than_inventing_a_hold() {
        let mut clock = rule("clock");
        clock.at_times = Some(json!(["06:00"]));
        let h = boarding_hold(
            &[clock],
            BoardFirings::default(),
            Some(3),
            0,
            Some(at("2026-09-07T20:10:00Z")),
            BoardingReadings::default(),
        );
        assert_eq!(h.held_because, None);
        // The depth trigger's absence is the sentence's claim; the clock
        // board that still exists is named after it (382d3383).
        assert!(
            h.next_board
                .starts_with("no depth rule is configured — nothing boards on dock depth"),
            "{}",
            h.next_board
        );
    }

    /// 382d3383: "no depth rule" is not "nothing holds". With a clock rule
    /// and NO depth rule, an open train is still a track hold — on the
    /// clock board too (`decide` checks the track for every departing
    /// verb) — and the surface must say so instead of `None`, which
    /// reads as a go-ahead.
    #[test]
    fn no_depth_rule_with_a_train_on_the_track_still_names_the_track_hold() {
        let mut clock = rule("clock");
        clock.at_times = Some(json!(["06:00"]));
        let h = boarding_hold(
            &[clock],
            BoardFirings::default(),
            Some(3),
            1,
            Some(at("2026-09-07T20:10:00Z")),
            BoardingReadings::default(),
        );
        assert_eq!(
            h.held_because.as_deref(),
            Some("track occupied (1 open train)"),
            "{h:?}"
        );
        assert!(
            h.next_board.contains("no depth rule is configured")
                && h.next_board.contains("the track clears")
                && h.next_board.contains("clock window"),
            "next_board must state the depth trigger is absent, the track hold, and the clock board that still happens: {}",
            h.next_board
        );
    }

    /// The same registry with a clear track: no hold, and the clock board
    /// is still named as the way anything boards.
    #[test]
    fn no_depth_rule_with_a_clear_track_names_the_clock_board_and_no_hold() {
        let mut clock = rule("clock");
        clock.at_times = Some(json!(["06:00"]));
        let h = boarding_hold(
            &[clock],
            BoardFirings::default(),
            Some(3),
            0,
            Some(at("2026-09-07T20:10:00Z")),
            BoardingReadings::default(),
        );
        assert_eq!(h.held_because, None);
        assert!(
            h.next_board.contains("no depth rule is configured")
                && h.next_board.contains("clock window"),
            "{}",
            h.next_board
        );
    }

    #[test]
    fn the_hold_rides_the_predicate_flat_on_the_wire() {
        let last = fired("2026-09-07T20:00:00Z", Some(0));
        let p = boarding_predicate(
            &[board_rule(4, 45)],
            Some(5),
            BoardFirings {
                depth: Some(&last),
                clock: None,
            },
            0,
            Some(at("2026-09-07T20:33:00Z")),
            BoardingReadings::default(),
        );
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v["threshold_met"], true);
        assert_eq!(v["held_because"], "cooldown — 12 min left");
        assert_eq!(v["cooldown_remaining_minutes"], 12);
        assert_eq!(v["last_board_at"], "2026-09-07T20:00:00Z");
        assert_eq!(
            v["next_board"],
            "boards on the next tick once the cooldown clears (12 min)"
        );
    }

    // ---- the readings: a failed read is not a negative answer ----

    /// Both reads failed, as the handler's `unwrap_or_default()` /
    /// `.ok().flatten()` left them indistinguishable from empty.
    fn unread() -> BoardingReadings {
        BoardingReadings {
            cadence: Reading::Unread,
            last_board: Reading::Unread,
        }
    }

    /// 31783deb: `active_rules()` failing arrived in the predicate as an
    /// empty rule list, so the payload said "No boarding cadence is
    /// configured" and "no depth rule is configured — nothing boards on
    /// dock depth". Both are claims about the REGISTRY, made by a process
    /// that could not read it — and on every deployment we run, false:
    /// there IS a depth rule. The comment above the read said it degraded
    /// to "unknown cadence"; the sentences said "is not configured".
    #[test]
    fn an_unread_cadence_says_so_rather_than_no_cadence_is_configured() {
        let p = boarding_predicate(&[], Some(2), BoardFirings::default(), 0, None, unread());
        assert!(
            !p.summary.contains("No boarding cadence is configured"),
            "{}",
            p.summary
        );
        assert!(p.summary.contains(CADENCE_UNREAD), "{}", p.summary);
        // The DOCK was read, so its count still stands: one failed read
        // must not silence the ones that answered.
        assert!(p.summary.contains("2 car(s) parked now"), "{}", p.summary);
        assert_ne!(
            p.hold.next_board,
            "no depth rule is configured — nothing boards on dock depth"
        );
        assert!(
            p.hold.next_board.contains(CADENCE_UNREAD),
            "{}",
            p.hold.next_board
        );
        // `None` here reads as "boards on the conductor's next tick".
        assert!(
            p.hold
                .held_because
                .as_deref()
                .is_some_and(|w| w.contains(CADENCE_UNREAD)),
            "{:?}",
            p.hold.held_because
        );
        // Still a window, never an hour — the invariant every arm holds.
        assert!(!p.hold.next_board.contains(':'), "{}", p.hold.next_board);
        // And the wire says which nulls above are unknowns.
        assert_eq!(p.cadence_reading, Reading::Unread);
        assert_eq!(p.hold.last_board_reading, Reading::Unread);
    }

    /// The track is read from the open-train list, and THAT read fails the
    /// whole request rather than degrading — so an unread cadence must not
    /// swallow it, the same way an unread dock does not.
    #[test]
    fn an_unread_cadence_still_names_the_track_hold_it_can_read() {
        let p = boarding_predicate(&[], Some(2), BoardFirings::default(), 1, None, unread());
        assert_eq!(
            p.hold.held_because.as_deref(),
            Some("track occupied (1 open train)")
        );
        assert!(
            p.hold.next_board.contains("track occupied (1 open train)"),
            "{}",
            p.hold.next_board
        );
        assert!(
            p.hold.next_board.contains(CADENCE_UNREAD),
            "{}",
            p.hold.next_board
        );
    }

    /// The firing half of 31783deb. `last_firing()` failing yields
    /// `held_because: null`, `cooldown_remaining_minutes: null` and
    /// `last_board_at: null` — which together read as "no cooldown in
    /// force, boards on the next tick". That is the permissive answer,
    /// produced by a failure, on a threshold-met dock.
    #[test]
    fn an_unread_firing_does_not_read_as_no_cooldown_in_force() {
        let h = boarding_hold(
            &[board_rule(4, 45)],
            BoardFirings::default(),
            Some(5),
            0,
            Some(at("2026-09-07T20:10:00Z")),
            BoardingReadings {
                cadence: Reading::Read,
                last_board: Reading::Unread,
            },
        );
        assert_ne!(h.next_board, "boards on the next tick");
        assert!(h.next_board.contains(FIRING_UNREAD), "{}", h.next_board);
        assert!(
            h.held_because
                .as_deref()
                .is_some_and(|w| w.contains(FIRING_UNREAD)),
            "{:?}",
            h.held_because
        );
        assert_eq!(h.cooldown_remaining_minutes, None);
        assert_eq!(h.last_board_at, None);
        assert_eq!(h.last_board_reading, Reading::Unread);
        assert!(!h.next_board.contains(':'), "{}", h.next_board);
    }

    /// The honest negative, which must survive: a board rule that has
    /// never fired answers `Ok(None)`, and "no cooldown is running" is
    /// then a fact, not a guess.
    #[test]
    fn a_board_rule_that_has_never_fired_still_boards_on_the_next_tick() {
        let h = boarding_hold(
            &[board_rule(4, 45)],
            BoardFirings::default(),
            Some(5),
            0,
            Some(at("2026-09-07T20:10:00Z")),
            BoardingReadings::default(),
        );
        assert_eq!(h.held_because, None);
        assert_eq!(h.next_board, "boards on the next tick");
        assert_eq!(h.last_board_reading, Reading::Read);
    }

    /// Two unread inputs, two admissions — in the conductor's own order
    /// (cooldown before depth), and a clock rule is exempt from both.
    #[test]
    fn an_unread_firing_and_an_unread_dock_name_both_admissions() {
        let mut clock = rule("clock");
        clock.at_times = Some(json!(["06:00"]));
        let h = boarding_hold(
            &[board_rule(4, 45), clock],
            BoardFirings::default(),
            None,
            0,
            Some(at("2026-09-07T20:10:00Z")),
            BoardingReadings {
                cadence: Reading::Read,
                last_board: Reading::Unread,
            },
        );
        assert_eq!(
            h.next_board,
            "cannot say — the board rule's last firing could not be read, so the cooldown \
             cannot be evaluated and the dock depth could not be read, so the 4-car \
             threshold cannot be evaluated — a scheduled clock window boards regardless \
             of the cooldown or the dock depth"
        );
        assert!(!h.next_board.contains(':'), "{}", h.next_board);
    }

    /// The wire shape: a null that nobody read is told apart from a null
    /// the registry reports, which neither null can do on its own. The
    /// dock settled the same question as `dock_source`.
    #[test]
    fn the_readings_ride_the_wire_beside_the_nulls_they_qualify() {
        let v = serde_json::to_value(boarding_predicate(
            &[],
            Some(0),
            BoardFirings::default(),
            0,
            None,
            unread(),
        ))
        .unwrap();
        assert!(v["dock_threshold"].is_null(), "{v}");
        assert!(v["cooldown_minutes"].is_null(), "{v}");
        assert_eq!(v["at_times"], json!([]), "{v}");
        assert!(v["last_board_at"].is_null(), "{v}");
        assert_eq!(v["cadence_reading"], "unread", "{v}");
        assert_eq!(v["last_board_reading"], "unread", "{v}");

        let read = serde_json::to_value(boarding_predicate(
            &[],
            Some(0),
            BoardFirings::default(),
            0,
            None,
            Default::default(),
        ))
        .unwrap();
        assert_eq!(read["cadence_reading"], "read", "{read}");
        assert_eq!(read["last_board_reading"], "read", "{read}");
    }

    /// The seam carries the readings end to end, and `build_status` —
    /// the caller that HOLDS the rows, including the denied reader's
    /// empty yard — still states the configured/absent answer.
    #[test]
    fn the_readings_reach_the_boarding_block_through_build_status_for() {
        let unknown = build_status_for(YardInputs::default(), Reading::Read, unread());
        assert_eq!(unknown.boarding.cadence_reading, Reading::Unread);
        assert!(
            unknown.boarding.summary.contains(CADENCE_UNREAD),
            "{}",
            unknown.boarding.summary
        );

        let all_read = build_status(YardInputs::default());
        assert_eq!(all_read.boarding.cadence_reading, Reading::Read);
        assert!(
            all_read
                .boarding
                .summary
                .contains("No boarding cadence is configured"),
            "{}",
            all_read.boarding.summary
        );
    }

    // ---- recent trains ----

    #[test]
    fn an_arrived_train_reports_its_journey_time() {
        let steps = vec![
            done(
                "collect",
                "Collect what is ready to board",
                "2026-09-03T06:00:00Z",
            ),
            done("arrived", "Train arrived", "2026-09-03T07:00:00Z"),
        ];
        let job = train(vec![], json!({}));
        let r = recent_train(&job, &steps);
        assert_eq!(r.outcome, "arrived");
        assert_eq!(r.journey_seconds, Some(3600));
    }

    #[test]
    fn a_cancelled_train_reads_its_outcome_from_metadata() {
        let job = train(vec![], json!({ "outcome": "cancelled" }));
        let r = recent_train(&job, &[]);
        assert_eq!(r.outcome, "cancelled");
        assert_eq!(r.journey_seconds, None);
    }

    #[test]
    fn a_train_with_no_terminal_evidence_is_unknown_never_a_guess() {
        let job = train(vec![], json!({}));
        assert_eq!(recent_train(&job, &[]).outcome, "unknown");
    }

    /// The live shape, measured 2026-09-08 on every closed train: the
    /// conductor stamps `collect`, but `arrived` is an outcome step the
    /// server completes, bare — the terminal instant is the job's
    /// `closed_at`. This is why `journey_seconds` was null on every
    /// train the board had ever shown.
    #[test]
    fn a_terminal_the_server_closed_reads_its_journey_from_the_job_closed_at() {
        let steps = vec![
            done(
                "collect",
                "Collect what is ready to board",
                "2026-09-08T02:03:05Z",
            ),
            done("converged", "Cluster converged", "2026-09-08T02:30:24Z"),
            step(
                "arrived",
                "Train arrived",
                StepStatus::Completed,
                json!({ "outcome_kind": "completed" }),
            ),
        ];
        let job = train(
            vec![],
            json!({
                "outcome": "arrived",
                "closed_at": "2026-09-08T02:30:25.263551771+00:00",
            }),
        );
        let r = recent_train(&job, &steps);
        assert_eq!(r.outcome, "arrived");
        assert_eq!(r.journey_seconds, Some(1640), "02:03:05 → 02:30:25");
    }

    #[test]
    fn a_cancelled_train_measures_boarding_to_its_cancellation() {
        // Cancelled AFTER boarding: the time it spent in the yard is a
        // journey too, read from the cancelled terminal's own stamp.
        let steps = vec![
            done(
                "collect",
                "Collect what is ready to board",
                "2026-09-08T01:18:00Z",
            ),
            done("cancelled", "Cancelled", "2026-09-08T01:46:42Z"),
        ];
        let job = train(vec![], json!({ "outcome": "cancelled" }));
        let r = recent_train(&job, &steps);
        assert_eq!(r.outcome, "cancelled");
        assert_eq!(r.journey_seconds, Some(1722));
    }

    #[test]
    fn a_train_that_never_boarded_has_no_journey() {
        // Closed (stamped) but the collect never completed: nothing to
        // measure from, so null — not zero, not opened_at.
        let steps = vec![step(
            "collect",
            "Collect what is ready to board",
            StepStatus::Skipped,
            json!({}),
        )];
        let job = train(
            vec![],
            json!({ "outcome": "cancelled", "closed_at": "2026-09-08T01:46:42Z" }),
        );
        assert_eq!(recent_train(&job, &steps).journey_seconds, None);
    }

    #[test]
    fn a_train_with_no_terminal_instant_has_no_journey() {
        // Boarded, terminal completed, but nothing stamped the instant
        // and the job carries no `closed_at`: no estimate.
        let steps = vec![
            done(
                "collect",
                "Collect what is ready to board",
                "2026-09-08T02:03:05Z",
            ),
            step(
                "arrived",
                "Train arrived",
                StepStatus::Completed,
                json!({ "outcome_kind": "completed" }),
            ),
        ];
        let job = train(vec![], json!({ "outcome": "arrived" }));
        assert_eq!(recent_train(&job, &steps).journey_seconds, None);
    }

    // ---- boarding instant ----

    #[test]
    fn an_open_train_reads_its_boarding_instant_from_the_collect_stamp() {
        let steps = vec![
            done(
                "collect",
                "Collect what is ready to board",
                "2026-09-08T02:03:05Z",
            ),
            done(
                "assemble",
                "Assemble the train branch",
                "2026-09-08T02:03:05Z",
            ),
            step("pr", "Open the batched PR", StepStatus::Ready, json!({})),
        ];
        let job = train(vec![], json!({}));
        let t = train_status(&job, &steps, None, &no_history(), None);
        assert_eq!(t.phase, TrainPhase::Boarding);
        assert_eq!(t.boarded_at.as_deref(), Some("2026-09-08T02:03:05Z"));
        // Additive on the wire: present as a string when known.
        let v = serde_json::to_value(&t).unwrap();
        assert_eq!(v["boarded_at"], "2026-09-08T02:03:05Z");
    }

    #[test]
    fn a_train_still_collecting_has_no_boarding_instant() {
        let steps = vec![step(
            "collect",
            "Collect what is ready to board",
            StepStatus::Ready,
            json!({}),
        )];
        let job = train(vec![], json!({}));
        let t = train_status(&job, &steps, None, &no_history(), None);
        assert_eq!(t.boarded_at, None);
        // And absent from the wire, like the other unknowns on the row.
        let v = serde_json::to_value(&t).unwrap();
        assert!(v.get("boarded_at").is_none());
    }

    // ---- the sidings lane (design c6bd173e, car 3 — edae6e8b) ----

    /// The status carries one row per boarded car of a MERGED train,
    /// judged on the car's own channel: an open train past its merge
    /// whose config car's manifests applied lands that car before the
    /// train arrives, while its software car waits on the converged
    /// step. Closed arrived trains contribute too, newest first behind
    /// the open ones. The reading itself is `landing::sidings`; this
    /// pins that the status wires it from the same rows the trains are
    /// built from.
    #[test]
    fn the_sidings_lane_judges_each_car_on_its_channel() {
        let mut config_car = train(
            vec![],
            json!({ "branch": "fix/manifest", "delivery_channel": "config" }),
        );
        config_car.kind = "ship-a-change".into();
        let mut software_car = train(
            vec![],
            json!({ "branch": "fix/crate", "delivery_channel": "software" }),
        );
        software_car.kind = "ship-a-change".into();
        let mut merged = done("merged", "Merged into main", "2026-09-04T11:00:00Z");
        merged.metadata["merge_ref"] = json!("34db7093e3b7");
        let open = vec![(
            train(
                vec![],
                json!({ "boarded_jobs": [config_car.id.to_string(), software_car.id.to_string()] }),
            ),
            vec![
                merged,
                done(
                    "deployed",
                    "Deployed to the playground",
                    "2026-09-04T11:00:00Z",
                ),
                step(
                    "converged",
                    "Cluster converged",
                    StepStatus::Ready,
                    json!({}),
                ),
            ],
        )];
        let mut converge = train(
            vec![],
            json!({ "opened_at": "2026-09-04T11:01:00Z", "closed_at": "2026-09-04T11:05:00Z" }),
        );
        converge.kind = crate::landing::CLUSTER_CONVERGE.into();
        converge.status = JobStatus::Closed;
        let converges = vec![(
            converge,
            vec![step(
                "run",
                "run",
                StepStatus::Completed,
                json!({ "result": "ok", "build_head": "34db709", "verify_s": "6" }),
            )],
        )];
        let cars = vec![config_car.clone(), software_car.clone()];
        let status = build_status(YardInputs {
            open_trains: &open,
            cars: &cars,
            converges: &converges,
            now: fixed_now(),
            ..Default::default()
        });
        assert_eq!(status.trains[0].phase, TrainPhase::Converging);
        let by_id = |id: &str| {
            status
                .sidings
                .iter()
                .find(|r| r.id == id)
                .unwrap_or_else(|| panic!("no siding row for {id}"))
        };
        let config = by_id(&config_car.id.to_string());
        assert_eq!(config.channel, "config");
        assert!(
            matches!(&config.landing, crate::landing::Landing::Landed { evidence, .. } if evidence.contains("34db709")),
            "{config:?}"
        );
        let software = by_id(&software_car.id.to_string());
        assert!(
            matches!(
                &software.landing,
                crate::landing::Landing::Converging { .. }
            ),
            "{software:?}"
        );
        // On the wire, tagged — the shape the floor reads.
        let v = serde_json::to_value(&status).unwrap();
        assert_eq!(v["sidings"][0]["landing"]["kind"], "landed");
        assert_eq!(v["sidings"][1]["landing"]["kind"], "converging");
        // An older payload without the lane still deserializes.
        let mut old = v.clone();
        old.as_object_mut().unwrap().remove("sidings");
        let back: YardStatus = serde_json::from_value(old).unwrap();
        assert!(back.sidings.is_empty());
    }

    // ---- the train's channel (cffef553) ----

    /// The conductor stamps `metadata.delivery_channel` on a train at
    /// board — the heaviest of its cars'. The row carries it so the yard
    /// can name a 'data train' without opening every car.
    #[test]
    fn a_train_carries_the_channel_the_conductor_stamped() {
        let job = train(
            vec![],
            json!({ "boarded_jobs": ["c1"], "delivery_channel": "data" }),
        );
        let t = train_status(&job, &[], None, &no_history(), None);
        assert_eq!(t.channel.as_deref(), Some("data"));
        let v = serde_json::to_value(&t).unwrap();
        assert_eq!(v["channel"], "data");
    }

    /// A train boarded before the stamp existed has no channel — drawn
    /// as nothing, never guessed into 'software'. Same for a stamp that
    /// names no channel the order knows.
    #[test]
    fn an_unstamped_train_has_no_channel() {
        let job = train(vec![], json!({ "boarded_jobs": ["c1"] }));
        let t = train_status(&job, &[], None, &no_history(), None);
        assert_eq!(t.channel, None);
        let v = serde_json::to_value(&t).unwrap();
        assert!(v.get("channel").is_none(), "absent from the wire, not null");
        let odd = train(
            vec![],
            json!({ "boarded_jobs": ["c1"], "delivery_channel": "firmware" }),
        );
        assert_eq!(
            train_status(&odd, &[], None, &no_history(), None).channel,
            None
        );
    }

    // ---- dock + policy ----

    #[test]
    fn a_dock_car_carries_branch_and_parked_since() {
        let mut job = train(vec![], json!({ "branch": "feat/x" }));
        job.kind = "ship-a-change".into();
        job.title = "A fix".into();
        let c = dock_car(&job);
        assert_eq!(c.branch.as_deref(), Some("feat/x"));
        assert_eq!(c.parked_since, "2026-09-03");
        assert_eq!(c.title, "A fix");
    }

    #[test]
    fn the_dock_keeps_a_phased_car_released_at_its_gated_head() {
        let head = "1111111111111111111111111111111111111111";
        let (mut job, mut steps) = car("fix/phased", review(json!({})));
        steps[0].status = StepStatus::Completed;
        let mut release = Step::new(job.id, "task", "Release", 1);
        release.spec_slug = Some("release".into());
        release.status = StepStatus::Completed;
        release.metadata = json!({
            "hold_sha": head,
            "release": {"sha": head, "verdict": "release", "review": "review-run"}
        });
        steps.push(release);
        job.metadata["regate_receipt"] = json!({"head": head});

        let row = dock_release_row(&job, &steps).expect("released car still stands on the dock");
        assert_eq!(row.car.branch.as_deref(), Some("fix/phased"));
        assert_eq!(row.reasons, ["Released at gated head 11111111"]);

        job.metadata[crate::car::OPERATOR_STOP] = json!(true);
        let stopped = dock_release_row(&job, &steps).expect("stopped car still stands on the dock");
        assert_eq!(stopped.reasons, ["car is stopped by an operator"]);
    }

    #[test]
    fn the_dock_shows_review_brakes_that_a_phased_car_still_carries() {
        let head = "1111111111111111111111111111111111111111";
        let (mut job, mut steps) = car("fix/phased", review(json!({"hold": "left on review"})));
        steps[0].status = StepStatus::Completed;
        let mut release = Step::new(job.id, "task", "Release", 1);
        release.spec_slug = Some("release".into());
        release.status = StepStatus::Completed;
        release.metadata = json!({
            "hold_sha": head,
            "release": {"sha": head, "verdict": "release", "review": "review-run"}
        });
        steps.push(release);
        job.metadata["regate_receipt"] = json!({"head": head});
        job.metadata[crate::dock_red::BASE_REGATE] = json!({
            crate::dock_red::RED: {
                "gate_run": "e77c4e30-349a-4dc5-844f-8117fe63b12d",
                "verdict": "failed",
                "checks": ["test"]
            }
        });
        let red = crate::dock_red::regate_red(&job.metadata).unwrap().reason();
        assert_eq!(
            dock_release_row(&job, &steps).unwrap().reasons,
            [
                String::from("Review step still held: left on review"),
                red.clone()
            ]
        );

        steps[0].metadata = json!({"operator_stop": true, "releaser": "emp-review-owner"});
        assert_eq!(
            dock_release_row(&job, &steps).unwrap().reasons,
            [
                String::from("Review step still stopped by an operator"),
                String::from("Review step still reserved for emp-review-owner"),
                red.clone(),
            ]
        );

        steps[0].metadata = json!({"hold": false, "releaser": null});
        assert_eq!(
            dock_release_row(&job, &steps).unwrap().reasons,
            [
                String::from("Review step still carries an unread release reservation"),
                red
            ]
        );
    }

    #[test]
    fn the_dock_shows_a_phased_car_red_regate_and_recorded_stop_reason() {
        let (mut job, mut steps) = car("fix/phased", review(json!({})));
        steps[0].status = StepStatus::Completed;
        let mut release = Step::new(job.id, "task", "Release", 1);
        release.spec_slug = Some("release".into());
        release.status = StepStatus::Active;
        release.metadata = json!({
            "hold": "wait for release",
            "operator_stop": "wait for the inspection"
        });
        steps.push(release);
        job.metadata[crate::dock_red::BASE_REGATE] = json!({
            crate::dock_red::RED: {
                "gate_run": "e77c4e30-349a-4dc5-844f-8117fe63b12d",
                "verdict": "failed",
                "checks": ["test"]
            }
        });
        let red = crate::dock_red::regate_red(&job.metadata).unwrap();

        let row = dock_release_row(&job, &steps).unwrap();
        assert_eq!(
            row.reasons,
            [
                "Release step held: wait for release".to_string(),
                "Release step stopped by an operator: wait for the inspection".to_string(),
                red.reason(),
            ]
        );
    }

    #[test]
    fn the_dock_shows_the_release_step_hold_and_a_release_at_another_head() {
        let old = "1111111111111111111111111111111111111111";
        let current = "2222222222222222222222222222222222222222";
        let (mut job, mut steps) = car("fix/phased", review(json!({})));
        steps[0].status = StepStatus::Completed;
        let mut release = Step::new(job.id, "task", "Release", 1);
        release.spec_slug = Some("release".into());
        release.status = StepStatus::Active;
        release.metadata = json!({"hold": "wait for release"});
        steps.push(release);

        let held = dock_release_row(&job, &steps).unwrap();
        assert_eq!(held.car.branch.as_deref(), Some("fix/phased"));
        assert_eq!(held.reasons, ["Release step held: wait for release"]);

        steps[1].metadata = json!({
            "hold_sha": old,
            "release": {"sha": old, "verdict": "release", "review": "review-run"}
        });
        let unread = dock_release_row(&job, &steps).unwrap();
        assert!(unread.reasons[0].starts_with("released at 11111111, head is unread:"));

        job.metadata["regate_receipt"] = json!({"head": current});
        let moved = dock_release_row(&job, &steps).unwrap();
        assert!(moved.reasons[0].starts_with("released at 11111111, head is 22222222:"));

        job.metadata["regate_receipt"] = json!({"head": old});
        let released = dock_release_row(&job, &steps).unwrap();
        assert_eq!(released.reasons, ["Released at gated head 11111111"]);
        steps[1].metadata = json!({"hold": true});
        job.metadata["train"] = json!("train1");
        assert!(dock_release_row(&job, &steps).is_none());
        job.metadata["train"] = Value::Null;
        steps[0].status = StepStatus::Ready;
        assert!(dock_release_row(&job, &steps).is_none());
    }

    #[test]
    fn the_dock_shows_both_a_release_step_hold_and_an_operator_stop() {
        let (job, mut steps) = car("fix/phased", review(json!({})));
        steps[0].status = StepStatus::Completed;
        let mut release = Step::new(job.id, "task", "Release", 1);
        release.spec_slug = Some("release".into());
        release.status = StepStatus::Active;
        release.metadata = json!({"hold": "wait for release", "operator_stop": true});
        steps.push(release);

        let both = dock_release_row(&job, &steps).unwrap();
        assert_eq!(both.reasons.len(), 2);
        assert_eq!(both.reasons[0], "Release step held: wait for release");
        assert!(both.reasons[1].starts_with("Release step stopped by an operator:"));

        steps[1].metadata = json!({"operator_stop": true});
        let stopped = dock_release_row(&job, &steps).unwrap();
        assert_eq!(stopped.reasons, both.reasons[1..]);
    }

    #[test]
    fn the_dock_shows_a_car_stop_beside_its_release_step_hold() {
        let (mut job, mut steps) = car("fix/phased", review(json!({})));
        steps[0].status = StepStatus::Completed;
        let mut release = Step::new(job.id, "task", "Release", 1);
        release.spec_slug = Some("release".into());
        release.status = StepStatus::Active;
        release.metadata = json!({"hold": "wait for release"});
        steps.push(release);

        assert_eq!(
            dock_release_row(&job, &steps).unwrap().reasons,
            ["Release step held: wait for release"]
        );

        job.metadata[crate::car::OPERATOR_STOP] = json!(true);
        assert_eq!(
            dock_release_row(&job, &steps).unwrap().reasons,
            [
                "Release step held: wait for release",
                "car is stopped by an operator",
            ]
        );
        steps[1].metadata = json!({});
        // Any shape is a brake, and one that says nothing adds nothing.
        for silent in [
            json!(true),
            json!(false),
            json!(null),
            json!(" "),
            json!({"reason": " "}),
        ] {
            job.metadata[crate::car::OPERATOR_STOP] = silent;
            assert_eq!(
                dock_release_row(&job, &steps).unwrap().reasons,
                ["car is stopped by an operator"]
            );
        }
        // What the stop door records, and a reason written alone.
        for (stop, said) in [
            (
                json!({"id": "6c1f0f0e-0000-4000-8000-000000000000", "by": "emp-ops",
                       "reason": "wait for the inspection"}),
                "car is stopped by an operator (emp-ops): wait for the inspection",
            ),
            (
                json!("wait for the inspection"),
                "car is stopped by an operator: wait for the inspection",
            ),
        ] {
            job.metadata[crate::car::OPERATOR_STOP] = stop;
            assert_eq!(dock_release_row(&job, &steps).unwrap().reasons, [said]);
        }
    }

    /// A car stopped while its review is still open is drawn held, not
    /// parked, exactly when boarding would refuse it (backlog 0c35b081,
    /// review 2d627913).
    #[test]
    fn the_dock_holds_a_stopped_car_whose_review_is_still_open() {
        let stop = json!({"by": "emp-ops", "reason": "wait for the inspection"});
        let said = "car is stopped by an operator (emp-ops): wait for the inspection";
        for (review_md, phased, reason) in [
            (json!({}), true, Some(said.to_string())),
            (
                json!({"hold": "needs review"}),
                true,
                Some(format!("needs review; {said}")),
            ),
            (json!({}), false, None),
        ] {
            let (mut job, mut steps) = car("fix/stopped", review(review_md));
            job.metadata[crate::car::OPERATOR_STOP] = stop.clone();
            if phased {
                let mut release = Step::new(job.id, "task", "Release", 1);
                release.spec_slug = Some(crate::eligibility::RELEASE_STEP.into());
                steps.push(release);
            }
            let mut seen = serde_json::to_value(&job).unwrap();
            seen["steps"] = serde_json::to_value(&steps).unwrap();
            assert_eq!(
                crate::car_release::boards_on_its_release(&seen, "").is_err(),
                phased,
                "case error: boarding judges otherwise"
            );
            let (parked, held) = dock_lanes(&[(job, steps)]);
            assert_eq!(held.first().map(|car| car.reason.clone()), reason);
            assert_eq!(parked.is_empty(), reason.is_some());
        }
    }

    #[test]
    fn both_dock_lanes_show_the_scope_of_a_recorded_green_regate() {
        let mut cars = [
            car("fix/free", review(json!({}))),
            car("fix/held", review(json!({"hold":"needs review"}))),
        ];
        for (job, _) in &mut cars {
            job.title = "Keep the write guard and freeze the completion date".into();
            job.metadata["regate_summary"] =
                json!("Keep the write guard. The completion-date pin was removed.");
            job.metadata["regate_receipt"] = json!("{\"verdict\":\"green\"}");
        }
        let (dock, held) = dock_lanes(&cars);
        assert_eq!(dock[0].title, "Keep the write guard");
        assert_eq!(held[0].car.title, "Keep the write guard");
        assert!(cars.iter().all(|(job, _)| {
            job.title == "Keep the write guard and freeze the completion date"
        }));
    }

    #[test]
    fn a_dock_headline_needs_both_current_prose_and_a_green_regate_receipt() {
        for metadata in [
            json!({}),
            json!({"regate_summary":"New scope"}),
            json!({"regate_summary":"New scope","regate_receipt":"unreadable"}),
            json!({"regate_summary":"New scope","regate_receipt":{"verdict":"red"}}),
            json!({"regate_summary":" \n ","regate_receipt":{"verdict":"green"}}),
        ] {
            let mut job = train(vec![], metadata);
            job.kind = "ship-a-change".into();
            job.title = "Original headline".into();
            assert_eq!(dock_car(&job).title, job.title);
        }

        let mut job = train(
            vec![],
            json!({"regate_summary":"  Narrow scope\nMore detail.","regate_receipt":{"verdict":"green"}}),
        );
        job.kind = "ship-a-change".into();
        assert_eq!(dock_car(&job).title, "Narrow scope");
    }

    fn train_conductor_policy() -> DeliveryPolicyRow {
        DeliveryPolicyRow {
            name: "train-conductor".into(),
            version: 3,
            max_red_trains: 2,
            stall_hours: 6,
            consist_budget_secs: 600,
            consist_output_budget: 2000,
            consist_files_named: 5,
            skip_reason_file_budget: 200,
            blip_cause_budget: 200,
            ci_host_floor_gb: 10,
            gate_queue_owner: crate::delivery::legacy_gate_queue_owner(),
            car_gate_age_bound_mins: crate::delivery::DEFAULT_CAR_GATE_AGE_BOUND_MINS,
            held_review_bound: crate::delivery::DEFAULT_HELD_REVIEW_BOUND,
            gate_queue_floor: crate::delivery::DEFAULT_GATE_QUEUE_FLOOR,
            channels: serde_json::Value::Null,
        }
    }

    #[test]
    fn policy_thresholds_surface_the_registry_numbers() {
        let policy = train_conductor_policy();
        let t = policy_thresholds(Some(&policy));
        assert_eq!(t.stall_hours, Some(6));
        assert_eq!(t.max_red_trains, Some(2));
        assert_eq!(t.held_review_bound, Some(10), "backlog 544984e5");
        assert_eq!(t.gate_queue_floor, Some(3), "backlog 9dbac3e7");
        // None policy → all None, never a fabricated default.
        assert_eq!(
            policy_thresholds(None),
            PolicyThresholds {
                stall_hours: None,
                max_red_trains: None,
                held_review_bound: None,
                gate_queue_floor: None,
            }
        );
    }

    /// Backlog 9dbac3e7 (fb016721, David 2026-12-03): the yard reports the
    /// gates' floor beside the queue. A car waiting is an open CAR gate-run
    /// queued for a bay: a running gate is in a bay, and a train's gate and
    /// main's full gate carry no builder's car.
    #[test]
    fn the_yard_reads_the_gate_queue_floor_beside_the_cars_waiting() {
        let mut train = queued_run("train/20261203-2200", "2026-12-03T22:00:00Z");
        train.metadata["train_gate"] = json!(true);
        let mut main = queued_run("main", "2026-12-03T22:01:00Z");
        main.metadata[crate::full_gate_on_main::MARK] = json!(true);
        let runs = vec![
            (
                queued_run("feat/waiting", "2026-12-03T22:02:00Z"),
                vec![in_flight_step()],
            ),
            (train, vec![in_flight_step()]),
            (main, vec![in_flight_step()]),
            (gate_run_on("feat/running", 2), vec![in_flight_step()]),
        ];
        let line = gates(&runs, 3, None).queued;
        assert_eq!(line.len(), 3, "the line itself still lists all three");
        let mut policy = train_conductor_policy();
        assert_eq!(
            gate_floor(Some(&policy), &runs, &line),
            Some(GateFloor {
                floor: 3,
                waiting: 1,
                below: true,
                reading: "queue 1 / floor 3".into(),
            })
        );
        policy.gate_queue_floor = 1;
        let at = gate_floor(Some(&policy), &runs, &line).expect("a policy read");
        assert_eq!(
            (at.below, at.reading.as_str()),
            (false, "queue 1 / floor 1")
        );
        // No policy read, no floor: never a fabricated default.
        assert_eq!(gate_floor(None, &runs, &line), None);
    }

    /// The status the yard serves carries the floor on its gates, read off
    /// the same policy as `policy.gate_queue_floor`.
    #[test]
    fn the_yard_status_serves_the_floor_on_its_gates() {
        let runs = vec![(
            queued_run("feat/waiting", "2026-12-03T22:02:00Z"),
            vec![in_flight_step()],
        )];
        let policy = train_conductor_policy();
        let status = build_status_for(
            YardInputs {
                policy: Some(&policy),
                gate_runs: &runs,
                ..YardInputs::default()
            },
            Reading::Read,
            BoardingReadings::default(),
        );
        let wire = serde_json::to_value(&status).expect("serializes");
        assert_eq!(wire["gates"]["floor"]["reading"], "queue 1 / floor 3");
        assert_eq!(wire["policy"]["gate_queue_floor"], 3);
        let unread = build_status_for(
            YardInputs {
                gate_runs: &runs,
                ..YardInputs::default()
            },
            Reading::Read,
            BoardingReadings::default(),
        );
        assert!(serde_json::to_value(&unread).expect("serializes")["gates"]["floor"].is_null());
    }

    // ---- stranded greens ----

    fn gate_run(branch: &str, metadata: Value) -> Job {
        let mut j = train(vec![], metadata);
        j.kind = "gate-run".into();
        j.metadata["branch"] = json!(branch);
        j
    }

    fn green_step() -> Step {
        step(
            "gate",
            "Gate",
            StepStatus::Completed,
            json!({ "verdict": "green" }),
        )
    }

    /// The branches a lane names, in its order — what these tests are
    /// about. The packet fields each row also carries are pinned once,
    /// by `a_stranded_green_carries_its_packet_and_head`.
    fn stranded_branches(out: &[StrandedGreen]) -> Vec<&str> {
        out.iter().map(|s| s.branch.as_str()).collect()
    }

    /// A measurement is never a branch's latest word, and is no lane's
    /// itself, whatever it said (review c12eba33 F1 and F2).
    #[test]
    fn a_measurement_hides_no_change_and_stands_in_no_lane() {
        let run = |stamp: &str, verdict: &str, measured: bool| {
            let mut source = json!({"branch": "fix/real"});
            if measured {
                source["measurement_only"] =
                    crate::stranded::measurement_declaration("Is this red a flake?").unwrap();
            }
            let mut metadata = crate::stranded::tests::resident_green(source);
            metadata["opened_at"] = json!(stamp);
            let mut row = gate_run("fix/real", metadata);
            row.status = JobStatus::Closed;
            let mut step = Step::new(row.id, "task", "Record the receipt", 0);
            step.status = boss_core::job::StepStatus::Completed;
            step.metadata = json!({"verdict": verdict});
            (row, vec![step])
        };
        let lanes = |runs: &[(Job, Vec<Step>)]| {
            [
                garage(runs, &[]).len(),
                limbo(runs, &[]).len(),
                stranded_greens(runs, &[]).len(),
                held_greens(runs, &[]).len(),
            ]
        };
        let real = |verdict: &str| run("2026-10-16T10:00:00Z", verdict, false);
        for (verdict, stands) in [
            ("failed", [1, 0, 0, 0]),
            ("lost", [0, 1, 0, 0]),
            ("refused", [0, 1, 0, 0]),
            ("green", [0, 0, 1, 0]),
        ] {
            assert_eq!(lanes(&[real(verdict)]), stands, "{verdict} alone");
            for reading in ["green", "failed", "lost", "refused", "unreadable"] {
                let measured = run("2026-10-16T12:00:00Z", reading, true);
                let alone = lanes(std::slice::from_ref(&measured));
                assert_eq!(alone, [0; 4], "measured {reading}");
                assert_eq!(
                    lanes(&[real(verdict), measured]),
                    stands,
                    "{verdict}, then measured {reading}"
                );
            }
        }
        // The control: an ordinary later gate is the branch's latest word.
        let later = run("2026-10-16T12:00:00Z", "green", false);
        assert_eq!(lanes(&[real("failed"), later]), [0, 0, 1, 0]);
    }

    #[test]
    fn a_green_gate_run_with_no_car_is_stranded() {
        let g = gate_run("feat/x", json!({}));
        let out = stranded_greens(&[(g, vec![green_step()])], &[]);
        assert_eq!(stranded_branches(&out), vec!["feat/x"]);
    }

    /// A stranded row names its PACKET and its head, not only its
    /// branch. The web approach lane draws a wagon per row and needs
    /// both — and used to recover them by re-scanning a window of
    /// gate-runs client-side, which is how a second, weaker copy of
    /// "is this green spent?" grew there and drew a phantom wagon for a
    /// re-railed branch all day on 2026-09-10 (CLAUDE.md §9a).
    #[test]
    fn a_stranded_green_carries_its_packet_and_head() {
        let mut g = gate_run("feat/x", json!({}));
        g.metadata["sha"] = json!("deadbeef");
        g.metadata["opened_at"] = json!("2026-09-09T18:00:00Z");
        let id = g.id.to_string();
        let out = stranded_greens(&[(g, vec![green_step()])], &[]);
        assert_eq!(
            out,
            vec![StrandedGreen {
                branch: "feat/x".into(),
                packet_id: id,
                sha: Some("deadbeef".into()),
                since: "2026-09-09T18:00:00Z".into(),
            }]
        );
        // A blank sha is no sha — a drawn head must be a head that is
        // on the record.
        let mut blank = gate_run("feat/y", json!({}));
        blank.metadata["sha"] = json!("");
        assert_eq!(
            stranded_greens(&[(blank, vec![green_step()])], &[])[0].sha,
            None
        );
    }

    #[test]
    fn a_green_gate_run_whose_branch_is_a_car_is_not_stranded() {
        let g = gate_run("feat/x", json!({}));
        let out = stranded_greens(&[(g, vec![green_step()])], &["feat/x".into()]);
        assert!(out.is_empty());
    }

    #[test]
    fn a_superseded_green_is_not_stranded() {
        let g = gate_run("feat/x", json!({ "superseded": true }));
        let out = stranded_greens(&[(g, vec![green_step()])], &[]);
        assert!(out.is_empty());
    }

    /// A green marked `hold` is deliberately waiting, not stranded: the
    /// operator gated it and chose not to park. Only the unheld green
    /// beside it is stranded.
    #[test]
    fn a_held_green_is_not_stranded() {
        let held = gate_run("feat/held", json!({ "hold": "lands at the next restart" }));
        let free = gate_run("feat/free", json!({}));
        let out = stranded_greens(
            &[(held, vec![green_step()]), (free, vec![green_step()])],
            &[],
        );
        assert_eq!(stranded_branches(&out), vec!["feat/free"]);
    }

    /// `boss rerail --finish` repoints a car at `<branch>-rerail` and
    /// stamps the ORIGINAL branch's gate-run `rerailed_to`. That green
    /// is spent — its car rides another branch — so it is not stranded
    /// (69daaba2: it read as stranded forever, even after the branch was
    /// deleted on the forge). The `rerailed_from` stamp on the new
    /// branch's gate-run is informational and changes nothing here.
    #[test]
    fn a_rerailed_green_is_not_stranded() {
        let old = gate_run("fix/x", json!({ "rerailed_to": "fix/x-rerail" }));
        let new = gate_run("fix/x-rerail", json!({ "rerailed_from": "fix/x" }));
        let out = stranded_greens(&[(old, vec![green_step()]), (new, vec![green_step()])], &[]);
        assert_eq!(stranded_branches(&out), vec!["fix/x-rerail"]);
        // An empty or null stamp is no stamp.
        for v in [json!(""), Value::Null] {
            let g = gate_run("fix/y", json!({ "rerailed_to": v }));
            assert_eq!(stranded_greens(&[(g, vec![green_step()])], &[]).len(), 1);
        }
    }

    /// `jobs.auto-park` writes `park_skipped` on a green it DECIDED not
    /// to file a car for — the branch had already landed, or its car was
    /// already aboard a train. The handler ran, looked and declined, so
    /// the green is spent, not forgotten; reading it as stranded put a
    /// landed branch on an operator's rescue list (e60398dc).
    #[test]
    fn an_auto_park_skipped_green_is_not_stranded() {
        let skipped = gate_run("fix/landed", json!({ "park_skipped": "landed" }));
        let free = gate_run("fix/free", json!({}));
        let out = stranded_greens(
            &[(skipped, vec![green_step()]), (free, vec![green_step()])],
            &[],
        );
        assert_eq!(stranded_branches(&out), vec!["fix/free"]);
    }

    /// The held list is the other half of the same predicate: a green
    /// no car claims, with a `hold` reason. It carries the reason and
    /// when the gate opened, so the surface can say "held — <why>" in
    /// its own colour instead of amber. Superseded, rerailed, red and
    /// car-claimed runs are not held any more than they are stranded.
    #[test]
    fn a_held_green_lists_as_held_with_its_reason_and_since() {
        let mut held = gate_run("feat/held", json!({ "hold": "lands at the next restart" }));
        held.metadata["opened_at"] = json!("2026-09-08T18:00:00Z");
        let bare = gate_run("feat/bare", json!({ "hold": true }));
        let claimed = gate_run("feat/claimed", json!({ "hold": "x" }));
        let free = gate_run("feat/free", json!({}));
        let rerailed = gate_run(
            "feat/old",
            json!({ "hold": "x", "rerailed_to": "feat/old-rerail" }),
        );
        let out = held_greens(
            &[
                (free, vec![green_step()]),
                (held, vec![green_step()]),
                (bare, vec![green_step()]),
                (claimed, vec![green_step()]),
                (rerailed, vec![green_step()]),
            ],
            &["feat/claimed".into()],
        );
        assert_eq!(
            out.iter()
                .map(|h| (h.branch.as_str(), h.reason.as_str(), h.since.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("feat/bare", "no reason recorded", "2026-09-03"),
                (
                    "feat/held",
                    "lands at the next restart",
                    "2026-09-08T18:00:00Z"
                ),
            ]
        );
    }

    // ---- the dock's two lanes: parked, and held ----

    /// A car on the dock, with the steps a car carries at the dock.
    fn car(branch: &str, review: Step) -> (Job, Vec<Step>) {
        let mut j = train(vec![], json!({ "branch": branch }));
        j.kind = "ship-a-change".into();
        (j, vec![review])
    }

    fn review(metadata: Value) -> Step {
        step("review", crate::car::REVIEW, StepStatus::Ready, metadata)
    }

    /// THE LANE. A car whose review step carries a `hold` is on the dock
    /// and cannot board, so it lists apart from the parked cars with the
    /// reason an operator wrote — never silently omitted, and never
    /// counted toward the depth that fires a train it would decline to
    /// join.
    #[test]
    fn a_held_car_lists_in_the_held_lane_with_its_reason() {
        let cars = vec![
            car("fix/free", review(json!({}))),
            car(
                "fix/held",
                review(json!({ "hold": "waiting on a kubectl delete" })),
            ),
            car("fix/bare", review(json!({ "hold": true }))),
        ];
        let (dock, held) = dock_lanes(&cars);
        assert_eq!(
            dock.iter().map(|d| d.branch.as_deref()).collect::<Vec<_>>(),
            vec![Some("fix/free")],
            "only the car that can move is parked"
        );
        assert_eq!(
            held.iter()
                .map(|h| (h.car.branch.as_deref(), h.reason.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (Some("fix/held"), "waiting on a kubectl delete"),
                (Some("fix/bare"), "no reason recorded"),
            ],
            "held cars list with their reason, in the dock's own order"
        );
    }

    /// A RED DOCK RE-GATE IS NOT BOARDABLE, AND THE YARD SAYS SO (backlog
    /// 2fccbfd6). Measured 2026-09-27: car 51ad323d stood on the dock
    /// from 11:50Z to past 15:10Z with its dock re-gate e77c4e30 red on
    /// `test`, and the yard drew it in the boardable lane beside cars
    /// that could leave. It lists in the held lane now, with the one
    /// sentence `dock_red` builds — gate-run and failing check named —
    /// and it does not count toward the depth that fires a train.
    #[test]
    fn a_car_whose_dock_regate_is_red_lists_in_the_held_lane_naming_the_check() {
        let red = crate::dock_red::RegateRed {
            gate_run: "e77c4e30-349a-4dc5-844f-8117fe63b12d".into(),
            head: "51cac5a1c0b5455defeec10c8ea344e1ee51fe97".into(),
            main: "620603309547562e3d27bde4433fa39cbd4ae6e5".into(),
            verdict: "failed".into(),
            checks: vec!["test".into()],
            garaged: false,
            returned: false,
        };
        let mut reds = car("feat/top-board", review(json!({})));
        reds.0.metadata[crate::dock_red::BASE_REGATE] =
            json!({ "main": red.main, "head": red.head, crate::dock_red::RED: red.to_value() });
        let mut running = car("fix/running", review(json!({})));
        running.0.metadata[crate::dock_red::BASE_REGATE] =
            json!({ "main": "m", "head": "h", "gate_run": "g" });
        let (dock, held) = dock_lanes(&[reds.clone(), running]);
        assert_eq!(
            dock.iter().map(|d| d.branch.as_deref()).collect::<Vec<_>>(),
            vec![Some("fix/running")],
            "a re-gate still running is no red"
        );
        assert_eq!(held.len(), 1, "{held:?}");
        assert_eq!(held[0].car.branch.as_deref(), Some("feat/top-board"));
        assert_eq!(held[0].reason, red.reason());
        assert!(held[0].reason.contains("e77c4e30"), "{}", held[0].reason);
        let status = build_status(YardInputs {
            dock_cars: &[reds],
            rules: &[board_rule(1, 45)],
            now: fixed_now(),
            ..Default::default()
        });
        assert_eq!(
            status.boarding.dock_depth,
            Some(0),
            "a red car fires no train"
        );
    }

    /// THE TRAP, PROVED RATHER THAN ASSERTED. `hold: false` is a RELEASED
    /// hold — an operator clearing the brake by writing the marker off
    /// rather than deleting the key — and a `truthy`/`is_some` reading of
    /// it strands the car in the held lane forever. The marker semantics
    /// live once, in `stranded::marked` (`null`/`false`/`""` are no
    /// marker), and this lane reads them there; a hold/no-hold test alone
    /// is green with the bug.
    #[test]
    fn a_released_hold_returns_the_car_to_the_parked_lane() {
        for released in [json!({ "hold": false }), json!({ "hold": "" }), json!({})] {
            let cars = vec![car("fix/released", review(released.clone()))];
            let (dock, held) = dock_lanes(&cars);
            assert_eq!(
                dock.len(),
                1,
                "a released hold boards again: {released} put the car in the held lane"
            );
            assert!(held.is_empty(), "{released} is not a hold");
        }
    }

    /// The hold lives on the REVIEW step and nowhere else — a `hold` on
    /// some other step is not the dock brake, and reading any step would
    /// make an unrelated annotation freeze a car.
    #[test]
    fn a_hold_on_another_step_is_not_the_dock_brake() {
        let mut c = car("fix/other", review(json!({})));
        c.1.push(step(
            "proven",
            "Proven in prod",
            StepStatus::Ready,
            json!({ "hold": "a note about the proof" }),
        ));
        let (dock, held) = dock_lanes(&[c]);
        assert_eq!(dock.len(), 1);
        assert!(held.is_empty());
    }

    /// The depth that fires a train counts only boardable cars. A dock of
    /// nothing but held cars is BELOW the threshold, and the summary says
    /// so — the reading that said "2 car(s) parked now — the dock
    /// threshold is met" while neither car could board (36c3d4ca).
    #[test]
    fn a_dock_of_only_held_cars_is_below_the_threshold() {
        let cars = vec![
            car("fix/h1", review(json!({ "hold": "on an operator action" }))),
            car("fix/h2", review(json!({ "hold": true }))),
        ];
        let status = build_status(YardInputs {
            dock_cars: &cars,
            rules: &[board_rule(2, 45)],
            now: fixed_now(),
            ..Default::default()
        });
        assert!(status.dock.is_empty(), "neither car is parked-and-ready");
        assert_eq!(status.held_cars.len(), 2);
        assert_eq!(status.boarding.dock_depth, Some(0));
        assert_eq!(status.boarding.threshold_met, Some(false));
    }

    /// The seam the handler reaches for when the `loading-dock` row could
    /// not be read: the SAME inputs, one reading apart. An empty slice is
    /// a count of zero under `Read` and carries no information under
    /// `Unread`, and only the caller knows which it handed over.
    #[test]
    fn an_unread_dock_reading_carries_an_unknown_depth_through_build_status() {
        let rules = [board_rule(4, 45)];
        let inputs = || YardInputs {
            dock_cars: &[],
            rules: &rules,
            now: fixed_now(),
            ..Default::default()
        };
        let read = build_status_for(inputs(), Reading::Read, BoardingReadings::default());
        assert_eq!(read.boarding.dock_depth, Some(0), "an empty dock, read");
        assert_eq!(read.boarding.threshold_met, Some(false));

        let unread = build_status_for(inputs(), Reading::Unread, BoardingReadings::default());
        assert_eq!(unread.boarding.dock_depth, None, "no dock, so no depth");
        assert_eq!(unread.boarding.threshold_met, None);
        assert!(
            unread.boarding.summary.contains(DEPTH_UNREAD),
            "{}",
            unread.boarding.summary
        );
        assert!(
            !unread.boarding.summary.contains("below the dock threshold"),
            "{}",
            unread.boarding.summary
        );
        // `build_status` is the read path, unchanged: a caller that says
        // nothing is asserting it read the dock.
        assert_eq!(build_status(inputs()).boarding.dock_depth, Some(0));
    }

    /// The two held lanes are different answers to "what cannot move":
    /// a held GREEN has no car yet (release = file one), a held CAR is on
    /// the dock (release = clear the marker). They ride the payload side
    /// by side so a surface never has to guess which one a row is.
    #[test]
    fn the_held_green_lane_and_the_held_car_lane_are_separate() {
        let held_green = gate_run("feat/green", json!({ "hold": "lands at the restart" }));
        let status = build_status(YardInputs {
            dock_cars: &[car(
                "fix/car",
                review(json!({ "hold": "on an operator action" })),
            )],
            gate_runs: &[(held_green, vec![green_step()])],
            now: fixed_now(),
            ..Default::default()
        });
        assert_eq!(
            status
                .held
                .iter()
                .map(|h| h.branch.as_str())
                .collect::<Vec<_>>(),
            vec!["feat/green"]
        );
        assert_eq!(
            status
                .held_cars
                .iter()
                .map(|h| h.car.branch.as_deref())
                .collect::<Vec<_>>(),
            vec![Some("fix/car")]
        );
    }

    /// A held car rides the wire as a dock row PLUS its reason — one
    /// definition of a dock row, flattened, so a surface draws it with
    /// the same fields it already draws parked cars with.
    #[test]
    fn a_held_car_serialises_as_a_dock_row_plus_its_reason() {
        let (dock, held) = dock_lanes(&[car("fix/held", review(json!({ "hold": "why" })))]);
        assert!(dock.is_empty());
        let v = serde_json::to_value(&held[0]).unwrap();
        assert_eq!(v["branch"], "fix/held");
        assert_eq!(v["reason"], "why");
        assert_eq!(v["parked_since"], "2026-09-03");
        assert!(v["id"].is_string());
        assert!(v["title"].is_string());
    }

    /// A FOLDED CAR SAYS SO (design 2f75d67d Q1, backlog 6e6ab9ac). A
    /// fold reuses the review step's `hold`, and a car already held when
    /// it was folded keeps its OWN reason — so the held row's reason read
    /// "waiting on a node" for a car that now lands only with its carrier.
    /// The fold was named only in the review cell, by the release
    /// decision (`car_fold::refuse_release`), which the yard computes per
    /// car and only for an operator-held car the viewer can read (review
    /// b639b5cf F2). The row now carries the carrier as a
    /// structured field of its own, read the way every marker is read
    /// (null, false and blank are no fold), and the wire omits it for
    /// every other car.
    #[test]
    fn a_folded_held_car_names_its_carrier_whatever_its_hold_says() {
        let carrier = "a4d3f84e-0000-4000-8000-000000000000";
        let (dock, held) = dock_lanes(&[
            car(
                "fix/folded",
                review(json!({
                    "hold": "waiting on a node",
                    (crate::car_fold::FOLDED_INTO): carrier,
                })),
            ),
            car("fix/held", review(json!({ "hold": "why" }))),
            car(
                "fix/undone",
                review(json!({ "hold": "why", (crate::car_fold::FOLDED_INTO): "" })),
            ),
        ]);
        assert!(dock.is_empty());
        assert_eq!(
            held.iter()
                .map(|h| (h.car.branch.as_deref(), h.folded_into.as_deref()))
                .collect::<Vec<_>>(),
            vec![
                (Some("fix/folded"), Some(carrier)),
                (Some("fix/held"), None),
                (Some("fix/undone"), None),
            ]
        );
        assert_eq!(
            held[0].reason, "waiting on a node",
            "its own hold reason stands"
        );
        let v = serde_json::to_value(&held[0]).unwrap();
        assert_eq!(v["folded_into"], carrier);
        let plain = serde_json::to_value(&held[1]).unwrap();
        assert!(plain.get("folded_into").is_none(), "{plain}");
        let older: HeldCar = serde_json::from_value(json!({
            "id": "x", "title": "t", "branch": "fix/old",
            "parked_since": "2026-09-03", "reason": "why"
        }))
        .unwrap();
        assert_eq!(
            older.folded_into, None,
            "an older server's row reads unfolded"
        );
    }

    /// A held car's STRIKES ride the row. The dock station stops listing
    /// a held car (36c3d4ca), so the yard's HELD lane is drawn from this
    /// row alone — and a row that carried the reason sentence without the
    /// count showed "held after 2 red trains" as prose while the strike
    /// itself stayed invisible (ac80357b). The conductor's `red_trains`
    /// stamp is the count, absent is 0, and a parked (unheld) car carries
    /// it the same way since the field lives on the dock row both lanes
    /// share.
    #[test]
    fn a_held_car_carries_its_red_train_count_and_a_clean_one_carries_zero() {
        let mut struck = car(
            "fix/struck",
            review(json!({ "hold": "held after 2 red trains" })),
        );
        struck.0.metadata["red_trains"] = json!(2);
        let clean = car("fix/clean", review(json!({ "hold": "waiting on a node" })));
        let mut parked = car("fix/parked", review(json!({})));
        parked.0.metadata["red_trains"] = json!(1);
        let (dock, held) = dock_lanes(&[struck, clean, parked]);
        assert_eq!(
            held.iter()
                .map(|h| (h.car.branch.as_deref(), h.car.red_trains))
                .collect::<Vec<_>>(),
            vec![(Some("fix/struck"), 2), (Some("fix/clean"), 0)],
            "a twice-struck held car carries 2; a clean held car carries 0"
        );
        assert_eq!(
            dock[0].red_trains, 1,
            "the parked lane carries the same field"
        );
        // On the wire it is a plain integer beside the reason, and a row
        // from an older server that lacks it reads back as 0.
        let v = serde_json::to_value(&held[0]).unwrap();
        assert_eq!(v["red_trains"], 2);
        let older: HeldCar = serde_json::from_value(json!({
            "id": "x", "title": "t", "branch": "fix/old",
            "parked_since": "2026-09-03", "reason": "why"
        }))
        .unwrap();
        assert_eq!(older.car.red_trains, 0);
    }

    /// The stamp is read as a count and nothing else: a negative, a
    /// string, or a fraction is NOT a strike (the client's `redTrainsOf`
    /// reads the same way, 2bb0d014), so a malformed stamp cannot paint
    /// a car struck.
    #[test]
    fn a_malformed_red_trains_stamp_reads_as_zero() {
        for bad in [json!(-1), json!("2"), json!(1.5), json!(null)] {
            let mut c = car("fix/bad", review(json!({})));
            c.0.metadata["red_trains"] = bad.clone();
            assert_eq!(dock_car(&c.0).red_trains, 0, "{bad} is not a strike count");
        }
    }

    /// The relaxed membership question takes the marker off and nothing
    /// else — the rest of a held car's metadata is the evidence a reader
    /// came for, and the input is left alone (immutable by default).
    #[test]
    fn stripping_the_hold_leaves_every_other_fact_and_the_input_intact() {
        let steps = vec![review(json!({ "hold": "why", "note": "keep me" }))];
        let stripped = steps_without_hold(&steps);
        assert_eq!(stripped[0].metadata, json!({ "note": "keep me" }));
        assert_eq!(
            steps[0].metadata["hold"], "why",
            "the caller's steps are not mutated"
        );
    }

    /// MONOTONE. Asking membership twice — as the row states it, then with
    /// the hold stripped — can only ADD a car, never drop one the row
    /// admits. Pinned with a predicate that REQUIRES the marker (the
    /// inverse of the dock row's), which the strip would fail: the car is
    /// still a member, because the row's own answer stands first.
    #[test]
    fn disregarding_the_hold_can_only_widen_the_dock_never_narrow_it() {
        let p: crate::station_queue::StationPredicate = serde_json::from_value(json!({
            "kind": "ship-a-change",
            "step": { "slug": "review", "metadata_equals": { "hold": "why" } },
        }))
        .unwrap();
        let (job, steps) = car("fix/held", review(json!({ "hold": "why" })));
        assert!(
            p.matches(&job, &steps),
            "the row admits it with the hold present"
        );
        assert!(
            !p.matches(&job, &steps_without_hold(&steps)),
            "and not with the hold stripped — the relaxation is the one at risk"
        );
        assert!(
            on_the_dock(&p, &job, &steps),
            "so the row's own answer has to stand: a relaxation that could \
             drop a member would hide a car instead of showing one"
        );
    }

    /// A car the row refuses for a reason that is NOT the hold stays
    /// refused. The relaxation lifts one marker, not the predicate.
    #[test]
    fn disregarding_the_hold_does_not_admit_a_car_refused_for_anything_else() {
        let p: crate::station_queue::StationPredicate = serde_json::from_value(json!({
            "kind": "ship-a-change",
            "metadata_absent": ["train"],
        }))
        .unwrap();
        let (mut job, steps) = car("fix/boarded", review(json!({ "hold": "why" })));
        job.metadata["train"] = json!("train/2026-09-10");
        assert!(
            !on_the_dock(&p, &job, &steps),
            "a boarded car has left the dock, held or not"
        );
    }

    #[test]
    fn a_red_gate_run_is_not_stranded() {
        let g = gate_run("feat/x", json!({}));
        let red = step(
            "gate",
            "Gate",
            StepStatus::Completed,
            json!({ "verdict": "red" }),
        );
        assert!(stranded_greens(&[(g, vec![red])], &[]).is_empty());
    }

    // ---- gate slots + garage ----

    /// A gate-run opened on a given day, so "latest wins" is testable.
    fn gate_run_on(branch: &str, day: u32) -> Job {
        let mut j = gate_run(branch, json!({}));
        j.opened_on = chrono::NaiveDate::from_ymd_opt(2026, 9, day).unwrap();
        j
    }

    /// A `record-verdict` step carrying a verdict and a receipt string
    /// with a `checks` array — the shape the runner writes.
    fn verdict_step(verdict: &str, checks: Value) -> Step {
        let receipt = serde_json::to_string(&json!({
            "verdict": verdict,
            "head": "e16708f69bc5b0a0a3f4bd1572f9db6dec76e7c8",
            "checks": checks,
        }))
        .unwrap();
        step(
            "record-verdict",
            "Record the receipt",
            StepStatus::Completed,
            json!({ "verdict": verdict, "receipt": receipt }),
        )
    }

    /// An in-flight gate-run has an unreported record-verdict step (no
    /// verdict yet). Kept Open by the shared `train()` helper.
    fn in_flight_step() -> Step {
        step(
            "record-verdict",
            "Record the receipt",
            StepStatus::Active,
            json!({}),
        )
    }

    #[test]
    fn active_gates_are_open_runs_with_no_verdict_sorted_deterministically() {
        // Two in-flight (different days), one already-green (excluded).
        let runs = vec![
            (gate_run_on("feat/later", 3), vec![in_flight_step()]),
            (gate_run_on("feat/early", 2), vec![in_flight_step()]),
            (
                gate_run_on("feat/done", 2),
                vec![verdict_step("green", json!([]))],
            ),
        ];
        let g = gates(&runs, 4, None);
        assert_eq!(g.capacity, 4);
        // Sorted by `since` then branch: the day-2 run precedes the day-3.
        let branches: Vec<&str> = g.active.iter().map(|a| a.branch.as_str()).collect();
        assert_eq!(branches, vec!["feat/early", "feat/later"]);
        assert_eq!(g.active[0].since, "2026-09-02");
        assert!(
            !g.active[0].packet_id.is_empty(),
            "the slot names its packet"
        );
    }

    /// A QUEUED gate-run HOLDS NO SLOT. `boss gate` files the packet
    /// when it is waiting for a slot (so the queue has an order the
    /// system of record owns, not a per-builder retry loop), and a
    /// waiting run has no Job, no pod and no workspace. Counted as
    /// active it would fill a gate bay that is genuinely free, and past
    /// [`GATE_MAX_ACTIVE_HOURS`] it would render `stale` — the surface
    /// reporting a corpse for a run that has not started. This is the
    /// same defect the refusal-as-`lost` packet was, one shape along.
    #[test]
    fn a_queued_gate_run_holds_no_slot() {
        let mut waiting = gate_run_on("feat/waiting", 2);
        waiting.metadata[QUEUED_AT] = json!("2026-09-02T01:00:00Z");
        let runs = vec![
            (gate_run_on("feat/running", 2), vec![in_flight_step()]),
            (waiting, vec![in_flight_step()]),
        ];
        let g = gates(&runs, 3, None);
        let branches: Vec<&str> = g.active.iter().map(|a| a.branch.as_str()).collect();
        assert_eq!(
            branches,
            vec!["feat/running"],
            "a run waiting for a slot is not occupying one"
        );
    }

    /// A TRAIN's gate-run in a bay (128b5496) is the train being tested,
    /// not a car being gated; the bay has to be able to say so, or the
    /// floor draws a `train/…` wagon that reads as a PR car and every
    /// viewer asks why a PR is in the gates (David, 2026-09-14, twice).
    /// The row carries the train's id when the run is a train gate, and
    /// nothing otherwise — a car's row does not change.
    #[test]
    fn a_train_gate_in_a_bay_names_its_train() {
        let mut tg = gate_run_on("train/20260914-1727", 2);
        tg.metadata["train_gate"] = json!(true);
        tg.metadata["train"] = json!("9a3af298-0000-4000-8000-000000000000");
        let mut queued_tg = gate_run_on("train/20260914-1800", 2);
        queued_tg.metadata["train_gate"] = json!(true);
        queued_tg.metadata["train"] = json!("b1b1b1b1-0000-4000-8000-000000000000");
        queued_tg.metadata[QUEUED_AT] = json!("2026-09-02T01:00:00Z");
        let runs = vec![
            (gate_run_on("feat/car", 2), vec![in_flight_step()]),
            (tg, vec![in_flight_step()]),
            (queued_tg, vec![in_flight_step()]),
        ];
        let g = gates(&runs, 2, None);
        let by_branch: std::collections::HashMap<&str, Option<&str>> = g
            .active
            .iter()
            .map(|a| (a.branch.as_str(), a.train.as_deref()))
            .collect();
        assert_eq!(by_branch["feat/car"], None, "a car's row carries no train");
        assert_eq!(
            by_branch["train/20260914-1727"],
            Some("9a3af298-0000-4000-8000-000000000000"),
            "a train gate names the train it tests"
        );
        assert_eq!(
            g.queued[0].train.as_deref(),
            Some("b1b1b1b1-0000-4000-8000-000000000000"),
            "and so does one waiting in line"
        );
    }

    /// An EMPTY marker is not a queued run. A `queued_at: ""` is the
    /// shape a cleared key leaves behind on a metadata merge that wrote
    /// a blank instead of deleting, and reading it as "queued" would
    /// hide a real running gate from the bays.
    #[test]
    fn a_blank_queued_marker_still_occupies_its_slot() {
        let mut launched = gate_run_on("feat/launched", 2);
        launched.metadata[QUEUED_AT] = json!("");
        let g = gates(&[(launched, vec![in_flight_step()])], 3, None);
        assert_eq!(g.active.len(), 1, "a blank marker is no marker");
    }

    /// A gate-run waiting in line, stamped the way `boss gate` stamps it.
    fn queued_run(branch: &str, queued_at: &str) -> Job {
        let mut j = gate_run_on(branch, 2);
        j.metadata[QUEUED_AT] = json!(queued_at);
        j
    }

    /// A gate-run that RAN: an `opened_at` instant and a verdict step
    /// completed at `done_at` — the pair a measured duration is read from.
    fn finished_run(
        branch: &str,
        opened_at: &str,
        verdict: &str,
        done_at: &str,
    ) -> (Job, Vec<Step>) {
        let mut j = gate_run_on(branch, 2);
        j.metadata["opened_at"] = json!(opened_at);
        let mut s = verdict_step(verdict, json!([]));
        s.completed_at = parse_instant(done_at);
        (j, vec![s])
    }

    /// The queue is a LIST, in the order the system of record set:
    /// oldest [`QUEUED_AT`] first, positions 1..n. Without this the floor
    /// showed three busy bays and nothing else, and a queued run was
    /// indistinguishable from a gate that never launched.
    #[test]
    fn queued_runs_are_listed_oldest_first_with_their_place_in_line() {
        let runs = vec![
            (
                queued_run("feat/third", "2026-09-02T01:20:00Z"),
                vec![in_flight_step()],
            ),
            (
                queued_run("feat/first", "2026-09-02T01:00:00Z"),
                vec![in_flight_step()],
            ),
            (
                queued_run("feat/second", "2026-09-02T01:10:00Z"),
                vec![in_flight_step()],
            ),
            (gate_run_on("feat/running", 2), vec![in_flight_step()]),
        ];
        let g = gates(&runs, 3, None);
        let branches: Vec<&str> = g.queued.iter().map(|q| q.branch.as_str()).collect();
        assert_eq!(branches, vec!["feat/first", "feat/second", "feat/third"]);
        let places: Vec<i32> = g.queued.iter().map(|q| q.position).collect();
        assert_eq!(places, vec![1, 2, 3], "positions are 1-based and dense");
        assert_eq!(g.queued[0].queued_at, "2026-09-02T01:00:00Z");
        assert!(
            !g.queued[0].packet_id.is_empty(),
            "the lane names its packet"
        );
        assert_eq!(
            g.active.len(),
            1,
            "a queued run is listed, never drawn into a bay"
        );
    }

    /// How long it has waited is read from the stamp against the clock.
    /// No clock is no claim — the same rule the rest of this module obeys.
    #[test]
    fn a_queued_run_reports_how_long_it_has_waited() {
        let runs = vec![(
            queued_run("feat/waiting", "2026-09-02T01:00:00Z"),
            vec![in_flight_step()],
        )];
        let g = gates(&runs, 3, Some(at("2026-09-02T01:10:00Z")));
        assert_eq!(g.queued[0].waiting_seconds, Some(600));
        assert_eq!(
            gates(&runs, 3, None).queued[0].waiting_seconds,
            None,
            "no clock, no elapsed"
        );
    }

    /// The estimate is MEASURED, not a constant: the median duration of
    /// the runs this window judged, less what the slot ahead has already
    /// spent. Here one run took 20 minutes, the occupied slot is 5 minutes
    /// in, and capacity is 1 — so the first in line waits ~15 minutes and
    /// the second that plus a whole gate.
    #[test]
    fn the_estimated_wait_comes_from_measured_gate_duration() {
        let mut running = gate_run_on("feat/running", 2);
        running.metadata["opened_at"] = json!("2026-09-02T01:55:00Z");
        let runs = vec![
            finished_run(
                "feat/measured",
                "2026-09-02T00:00:00Z",
                "green",
                "2026-09-02T00:20:00Z",
            ),
            (running, vec![in_flight_step()]),
            (
                queued_run("feat/one", "2026-09-02T01:56:00Z"),
                vec![in_flight_step()],
            ),
            (
                queued_run("feat/two", "2026-09-02T01:57:00Z"),
                vec![in_flight_step()],
            ),
        ];
        let g = gates(&runs, 1, Some(at("2026-09-02T02:00:00Z")));
        assert_eq!(g.typical_seconds, Some(1200), "the measured median gate");
        assert_eq!(g.queued[0].estimated_wait_seconds, Some(900));
        assert_eq!(
            g.queued[1].estimated_wait_seconds,
            Some(900 + 1200),
            "the second waits for the first to run too"
        );
    }

    /// A GATE-RUN'S AGE IS TWO AGES (backlog 4d088a7e). Measured
    /// 2026-09-28 on gate-run 6d5d85fb: opened 01:44, its runner pod 14
    /// minutes old, and every surface read "open 60 min" because the
    /// packet's age was the only one it had — David asked what the gate
    /// that had been going for an hour was doing, and the answer took
    /// kubectl. With `launched_at` stamped when the Job is created, the
    /// bay says both: 46 minutes in line, 14 running.
    #[test]
    fn an_active_gate_reads_its_queued_and_running_ages_apart() {
        let mut run = gate_run_on("fix/drift-names", 2);
        run.metadata["opened_at"] = json!("2026-09-28T01:44:00Z");
        run.metadata[LAUNCHED_AT] = json!("2026-09-28T02:30:00Z");
        let g = gates(
            &[(run, vec![in_flight_step()])],
            3,
            Some(at("2026-09-28T02:44:00Z")),
        );
        let a = &g.active[0];
        assert_eq!(
            a.since, "2026-09-28T02:30:00Z",
            "a bay is occupied from its launch, never from its place in line"
        );
        assert_eq!(a.launched_at.as_deref(), Some("2026-09-28T02:30:00Z"));
        assert_eq!(a.queued_seconds, Some(46 * 60), "46 minutes in line");
        assert_eq!(a.running_seconds, Some(14 * 60), "14 minutes running");
        assert!(!a.troubled, "no measured median judges nothing");
    }

    /// A RUNNING BAY IS DATED FROM ITS LAUNCH (backlog e6e72ee7).
    /// Measured live 2026-10-19 04:13Z: gate-run f34769a4 took its place
    /// in line at 03:53:47Z, was filed 03:54:11Z and launched 04:09:22Z,
    /// and /api/yard/regions labelled bay 3 "gating … since 03:54:11" —
    /// fifteen minutes of queue read as fifteen minutes of gate. The
    /// 2026-10-17 case was three hours. The line keeps the wait
    /// (`queued_seconds`); the bay's `since` is the Job's start, and only
    /// a run with no launch stamp falls back to its filing, the one
    /// instant it has (exact for the conductor's train gates, which are
    /// filed and launched in one act). An unparseable launch stamp is no
    /// stamp. Slots order by the same instant.
    #[test]
    fn a_running_bay_is_dated_from_its_launch_never_its_place_in_line() {
        let mut waited = gate_run_on("fix/waited", 2);
        waited.metadata["opened_at"] = json!("2026-10-19T03:54:11.094382901+00:00");
        waited.metadata[LAUNCHED_AT] = json!("2026-10-19T04:09:22Z");
        let mut train = gate_run_on("train/20261019-0347", 2);
        train.metadata["opened_at"] = json!("2026-10-19T03:50:21.360459300+00:00");
        let mut garbled = gate_run_on("fix/garbled", 2);
        garbled.metadata["opened_at"] = json!("2026-10-19T04:00:00Z");
        garbled.metadata[LAUNCHED_AT] = json!("soon-ish");
        let runs = vec![
            (waited, vec![in_flight_step()]),
            (train, vec![in_flight_step()]),
            (garbled, vec![in_flight_step()]),
        ];
        let g = gates(&runs, 3, Some(at("2026-10-19T04:13:00Z")));
        let by = |b: &str| g.active.iter().find(|a| a.branch == b).unwrap();
        assert_eq!(by("fix/waited").since, "2026-10-19T04:09:22Z");
        assert_eq!(by("fix/waited").queued_seconds, Some(15 * 60 + 10));
        assert_eq!(by("fix/waited").running_seconds, Some(3 * 60 + 38));
        assert_eq!(
            by("train/20261019-0347").since,
            "2026-10-19T03:50:21.360459300+00:00"
        );
        assert_eq!(by("fix/garbled").since, "2026-10-19T04:00:00Z");
        let order: Vec<&str> = g.active.iter().map(|a| a.branch.as_str()).collect();
        assert_eq!(
            order,
            vec!["train/20261019-0347", "fix/garbled", "fix/waited"]
        );
    }

    /// A run with no launch stamp — filed before 2026-09-28 — is running
    /// since it opened, which is the only instant it has; how long it
    /// waited is UNKNOWN, never zero. No clock is no running age.
    #[test]
    fn an_unstamped_run_runs_from_its_opening_and_its_wait_is_unknown() {
        let mut run = gate_run_on("fix/old", 2);
        run.metadata["opened_at"] = json!("2026-09-28T01:44:00Z");
        let runs = vec![(run, vec![in_flight_step()])];
        let g = gates(&runs, 3, Some(at("2026-09-28T02:44:00Z")));
        assert_eq!(g.active[0].launched_at, None);
        assert_eq!(g.active[0].queued_seconds, None);
        assert_eq!(g.active[0].running_seconds, Some(3600));
        assert_eq!(gates(&runs, 3, None).active[0].running_seconds, None);
    }

    /// THE MEDIAN IS RUNNING TIME, AND TWICE IT IS TROUBLE. A judged run
    /// that waited 40 minutes and ran 20 measures 20, not an hour — a
    /// queue must not teach the floor that gates are slow. Against that
    /// median, the bay 41 minutes into its run is the troubled one, and
    /// the bay that waited two hours to run for 30 is not: nor is it a
    /// corpse, because the gate Job's deadline counts from the Job.
    #[test]
    fn the_median_is_running_time_and_a_run_past_twice_it_is_troubled() {
        let (mut measured, steps) = finished_run(
            "feat/measured",
            "2026-09-28T00:00:00Z",
            "green",
            "2026-09-28T01:00:00Z",
        );
        measured.metadata[LAUNCHED_AT] = json!("2026-09-28T00:40:00Z");
        let mut waited = gate_run_on("feat/waited-long", 2);
        waited.metadata["opened_at"] = json!("2026-09-28T01:00:00Z");
        waited.metadata[LAUNCHED_AT] = json!("2026-09-28T04:00:00Z");
        let mut slow = gate_run_on("feat/running-long", 2);
        slow.metadata["opened_at"] = json!("2026-09-28T03:49:00Z");
        slow.metadata[LAUNCHED_AT] = json!("2026-09-28T03:49:00Z");
        let runs = vec![
            (measured, steps),
            (waited, vec![in_flight_step()]),
            (slow, vec![in_flight_step()]),
        ];
        let g = gates(&runs, 3, Some(at("2026-09-28T04:30:00Z")));
        assert_eq!(g.typical_seconds, Some(1200), "launch to verdict, 20m");
        let by: std::collections::HashMap<&str, &ActiveGate> =
            g.active.iter().map(|a| (a.branch.as_str(), a)).collect();
        let waited = by["feat/waited-long"];
        assert_eq!(waited.queued_seconds, Some(3 * 3600));
        assert!(!waited.troubled, "30m running < 2 × 20m");
        assert!(!waited.stale, "3h30 since filing, 30m since its Job");
        let slow = by["feat/running-long"];
        assert_eq!(slow.running_seconds, Some(41 * 60));
        assert!(slow.troubled, "41m running > 2 × 20m");
    }

    /// Nothing measured means no estimate — a wait nobody can derive is
    /// reported as unknown, never as a number the page invented.
    #[test]
    fn no_measured_run_means_no_estimate() {
        let runs = vec![(
            queued_run("feat/waiting", "2026-09-02T01:00:00Z"),
            vec![in_flight_step()],
        )];
        let g = gates(&runs, 3, Some(at("2026-09-02T01:10:00Z")));
        assert_eq!(g.typical_seconds, None);
        assert_eq!(g.queued[0].estimated_wait_seconds, None);
    }

    /// A free bay is a wait of nothing: `boss gate` queues on the count
    /// it saw, and a slot can free before its next poll.
    #[test]
    fn a_free_bay_makes_the_estimated_wait_nil() {
        let runs = vec![
            finished_run(
                "feat/measured",
                "2026-09-02T00:00:00Z",
                "green",
                "2026-09-02T00:20:00Z",
            ),
            (
                queued_run("feat/waiting", "2026-09-02T01:00:00Z"),
                vec![in_flight_step()],
            ),
        ];
        let g = gates(&runs, 3, Some(at("2026-09-02T01:10:00Z")));
        assert_eq!(g.queued[0].estimated_wait_seconds, Some(0));
    }

    /// A run that never reached a check measures a DEATH, not a gate: a
    /// `lost` verdict, and a duration past the Job's own deadline, are
    /// both dropped from the measurement.
    #[test]
    fn a_lost_or_impossible_run_is_not_a_measurement() {
        let lost = finished_run(
            "feat/lost",
            "2026-09-02T00:00:00Z",
            "lost",
            "2026-09-02T00:05:00Z",
        );
        let corpse = finished_run(
            "feat/corpse",
            "2026-09-01T00:00:00Z",
            "failed",
            "2026-09-02T00:00:00Z",
        );
        let g = gates(&[lost, corpse], 3, Some(at("2026-09-02T01:00:00Z")));
        assert_eq!(g.typical_seconds, None);
    }

    #[test]
    fn capacity_is_the_number_passed_never_a_constant() {
        // The same runs render into whatever capacity the policy set.
        let runs = vec![(gate_run_on("feat/x", 2), vec![in_flight_step()])];
        assert_eq!(gates(&runs, 3, None).capacity, 3);
        assert_eq!(gates(&runs, 7, None).capacity, 7);
    }

    #[test]
    fn a_closed_gate_run_never_occupies_a_slot() {
        // A gate-run whose Job has closed (verdict aside) is not in the
        // gates — a slot holds a car being assessed RIGHT NOW.
        let mut j = gate_run_on("feat/x", 2);
        j.status = JobStatus::Closed;
        let g = gates(&[(j, vec![in_flight_step()])], 3, None);
        assert!(g.active.is_empty());
    }

    #[test]
    fn the_garage_holds_a_branch_whose_latest_gate_is_red() {
        let runs = vec![(
            gate_run_on("feat/x", 3),
            vec![verdict_step(
                "failed",
                json!([
                    {"name": "clippy", "result": "pass"},
                    {"name": "test", "result": "fail"},
                ]),
            )],
        )];
        let g = garage(&runs, &[]);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].branch, "feat/x");
        assert_eq!(g[0].failed_check.as_deref(), Some("test"));
        assert_eq!(g[0].since, "2026-09-03");
    }

    /// The garage said WHICH check failed and not WHY, though the
    /// receipt has carried the why since #372 (`fails_excerpt`, backlog
    /// 5708cbd5): an operator opened the packet to read an assertion
    /// that was one field away (backlog 6730dccb). The car now carries
    /// the first line of the failed check's excerpt that reads as the
    /// failure — the panic line here, past the `---- stdout ----` header.
    #[test]
    fn the_garage_says_what_the_assertion_said() {
        let raw = serde_json::to_string(&json!({
            "verdict": "failed",
            "head": "e16708f69bc5b0a0a3f4bd1572f9db6dec76e7c8",
            "checks": [
                {"name": "clippy", "result": "pass"},
                {"name": "test", "result": "fail"},
            ],
            "fails": ["test: refuses_while_legacy - panicked at yard.rs:9: assertion failed: refused"],
            "fails_excerpt": {
                "test": "---- refuses_while_legacy stdout ----\nthread 'refuses_while_legacy' panicked at crates/core/boss-jobs/src/yard.rs:9:5:\nassertion failed: refused\n\nfailures:\n    refuses_while_legacy"
            },
        }))
        .unwrap();
        let steps = vec![step(
            "record-verdict",
            "Record the receipt",
            StepStatus::Completed,
            json!({ "verdict": "failed", "receipt": raw }),
        )];
        let g = garage(&[(gate_run_on("feat/x", 3), steps)], &[]);
        assert_eq!(g[0].failed_check.as_deref(), Some("test"));
        assert_eq!(
            g[0].failed_line.as_deref(),
            Some(
                "thread 'refuses_while_legacy' panicked at crates/core/boss-jobs/src/yard.rs:9:5:"
            )
        );
    }

    /// A receipt written before `fails_excerpt` existed (every landed
    /// car's) names its check and carries no line — `None`, never a
    /// fabricated why; and the `checks`-shaped garage test above, whose
    /// receipt has no excerpt either, keeps reading as it did.
    #[test]
    fn a_receipt_without_an_excerpt_names_no_failed_line() {
        let runs = vec![(
            gate_run_on("feat/x", 3),
            vec![verdict_step(
                "failed",
                json!([{"name": "test", "result": "fail"}]),
            )],
        )];
        let g = garage(&runs, &[]);
        assert_eq!(g[0].failed_check.as_deref(), Some("test"));
        assert_eq!(g[0].failed_line, None);
        // Present-and-empty — a green receipt's `{}` — is the same absence.
        let steps = vec![step(
            "record-verdict",
            "Record the receipt",
            StepStatus::Completed,
            json!({ "verdict": "failed", "receipt": serde_json::to_string(&json!({
                "verdict": "failed", "fails": ["test"], "fails_excerpt": {}
            })).unwrap() }),
        )];
        assert_eq!(failed_line(&steps), None);
    }

    /// The line the garage picks: the first that MARKS the failure
    /// (`panicked at`, `assertion`, `error:`, `FAILED`), so a clippy
    /// excerpt reads its `error:` and not its `Checking …` preamble;
    /// with no marker, the first non-empty line that is not the runner's
    /// own omission note; and never longer than 200 chars — a status
    /// line, not the excerpt.
    #[test]
    fn the_failed_line_is_the_first_marker_line_bounded() {
        let with = |excerpt: &str| {
            vec![step(
                "record-verdict",
                "Record the receipt",
                StepStatus::Completed,
                json!({ "verdict": "failed", "receipt": serde_json::to_string(&json!({
                    "verdict": "failed",
                    "checks": [{"name": "clippy", "result": "fail"}],
                    "fails_excerpt": {"clippy": excerpt},
                })).unwrap() }),
            )]
        };
        assert_eq!(
            failed_line(&with(
                "    Checking boss-jobs v0.1.0\nerror: unused variable `x`\n  --> src/yard.rs:1:1"
            ))
            .as_deref(),
            Some("error: unused variable `x`")
        );
        assert_eq!(
            failed_line(&with("error[E0308]: mismatched types\n --> crates/b/src/l.rs:2:5\nerror: could not compile `boss-b` (lib test) due to 1 previous error")).as_deref(),
            Some("error[E0308]: mismatched types")
        );
        assert_eq!(
            failed_line(&with(
                "error: could not compile `boss-a`\nerror[E0308]: mismatched types"
            ))
            .as_deref(),
            Some("error[E0308]: mismatched types")
        );
        assert_eq!(
            failed_line(&with("error: could not compile `boss-a`")).as_deref(),
            Some("error: could not compile `boss-a`")
        );
        // The runner keeps up to 40 lines of context above the first
        // header, and cargo's roll-call sits there: the panic outranks
        // the `test … FAILED` line that names the same test.
        assert_eq!(
            failed_line(&with("test refuses ... FAILED\ntest other ... ok\n\n---- refuses stdout ----\nthread 'refuses' panicked at src/yard.rs:9:5:\nassertion failed: refused")).as_deref(),
            Some("thread 'refuses' panicked at src/yard.rs:9:5:")
        );
        // No marker: the first line that says something, past the
        // runner's "... (N line(s) ... omitted" note and blank lines.
        assert_eq!(
            failed_line(&with("... (12 line(s) before the first failure marker omitted; the Job log replay has them)\n\n  disk floor: 3 GB free")).as_deref(),
            Some("disk floor: 3 GB free")
        );
        // Bounded, and saying so.
        let long = format!("error: {}", "x".repeat(300));
        let got = failed_line(&with(&long)).unwrap();
        assert_eq!(got.chars().count(), 201);
        assert!(got.ends_with('…'), "{got}");
        // Nothing but whitespace is no line.
        assert_eq!(failed_line(&with("  \n\n")), None);
    }

    #[test]
    fn a_timestamped_machine_error_precedes_its_wrapper_in_the_failed_line() {
        let log = std::fs::read_to_string(
            boss_testing::repo_root()
                .join("crates/core/boss-testing/tests/fixtures/svelte-machine-dd305699.txt"),
        )
        .unwrap();
        let warning = log.lines().find(|line| line.contains(" WARNING ")).unwrap();
        let diagnostic = log
            .lines()
            .find(|line| line.starts_with("1795425023932 ERROR "))
            .unwrap();
        let wrapper = log
            .lines()
            .find(|line| line.starts_with("error: script "))
            .unwrap();
        let excerpt = format!("{warning}\n{diagnostic}\n{wrapper}");
        let steps = vec![step(
            "record-verdict",
            "Record the receipt",
            StepStatus::Completed,
            json!({"receipt":serde_json::to_string(&json!({
                "verdict":"failed", "checks":[{"name":"svelte-check","result":"fail"}],
                "fails_excerpt":{"svelte-check":excerpt}
            })).unwrap()}),
        )];
        let line = failed_line(&steps).unwrap();
        assert!(
            line.starts_with("1795425023932 ERROR \"src/me/myday-read.test.ts\" 144:32"),
            "the yard must name the same diagnostic as the runner, not its wrapper: {line}"
        );
        assert!(line.contains("No overload matches this call"), "{line}");
        assert_eq!(line.chars().count(), FAILED_LINE_CHARS + 1);
        assert!(line.ends_with('…'));
    }

    #[test]
    fn compiler_error_pattern_matches_the_runners_definition() {
        let runner =
            std::fs::read_to_string(boss_testing::repo_root().join("infra/gate-runner/run.sh"))
                .unwrap();
        let definition = format!("RE_ERROR = re.compile(r\"{ERROR_LINE_PATTERN}\")");
        assert_eq!(runner.lines().filter(|line| *line == definition).count(), 1);
        let re = regex::Regex::new(ERROR_LINE_PATTERN).unwrap();
        for line in [
            "error[E0308]: mismatch",
            "error: unused",
            " Error: failed",
            "ERROR failed",
            "1795425023932 ERROR \"src/me/myday-read.test.ts\" 144:32 \"No overload matches this call\"",
        ] {
            assert!(re.is_match(line), "{line}");
        }
        for line in [
            "warning[E0308]: mismatch",
            "error[E12345]: mismatch",
            "error[lint]: mismatch",
            "note: error[E0308]: mismatch",
            "1795425023924 WARNING \"src/warn.svelte\" 1:2 \"mentions ERROR without failing\"",
        ] {
            assert!(!re.is_match(line), "{line}");
        }
    }

    /// Two failed checks: the line comes from the FIRST failed check the
    /// receipt names that has an excerpt, so the garage's line matches
    /// the head of its `failed_check` list.
    #[test]
    fn the_failed_line_follows_the_first_named_check_with_an_excerpt() {
        let raw = serde_json::to_string(&json!({
            "verdict": "failed",
            "checks": [
                {"name": "fmt", "result": "fail"},
                {"name": "clippy", "result": "fail"},
                {"name": "test", "result": "fail"},
            ],
            "fails_excerpt": {
                "test": "assertion failed: later",
                "clippy": "error: first with an excerpt",
            },
        }))
        .unwrap();
        let steps = vec![step(
            "record-verdict",
            "Record the receipt",
            StepStatus::Completed,
            json!({ "verdict": "failed", "receipt": raw }),
        )];
        assert_eq!(failing_check(&steps).as_deref(), Some("fmt, clippy, test"));
        assert_eq!(
            failed_line(&steps).as_deref(),
            Some("error: first with an excerpt")
        );
    }

    /// Train #361, 2026-09-14: its own gate-run (`train/20260914-1641`,
    /// filed by the conductor under design 128b5496) went red and the
    /// garage drew it as a car awaiting rework. A train gate is the
    /// TRAIN's verdict — it renders on the train card, it strikes the
    /// cars aboard, and no builder reworks a `train/…` branch — so it is
    /// no car in the garage, and no car in limbo when it is lost, the
    /// way the held lane already refuses to call it a stranded green.
    #[test]
    fn a_train_gate_is_no_car_in_the_garage_or_limbo() {
        let mut red = gate_run_on("train/20260914-1641", 3);
        red.metadata["train_gate"] = json!(true);
        red.metadata["train"] = json!("7cf3e5fe-b8c7-4cc5-af4c-8f47f6a94b1f");
        let mut lost = gate_run_on("train/20260914-1555", 3);
        lost.metadata["train_gate"] = json!(true);
        let runs = vec![
            (
                red,
                vec![verdict_step(
                    "failed",
                    json!([{"name": "test", "result": "fail"}]),
                )],
            ),
            (lost, vec![verdict_step("lost", json!([]))]),
            // A car's red beside them still garages.
            (
                gate_run_on("feat/x", 3),
                vec![verdict_step(
                    "failed",
                    json!([{"name": "test", "result": "fail"}]),
                )],
            ),
        ];
        let g = garage(&runs, &[]);
        assert_eq!(
            g.iter().map(|c| c.branch.as_str()).collect::<Vec<_>>(),
            vec!["feat/x"],
            "the train's red is the train's, not a car's"
        );
        assert!(
            limbo(&runs, &[]).is_empty(),
            "a lost train gate is relaunched by the conductor, not reworked by a builder"
        );
    }

    /// Main's full gate (backlog 77596188) is main's verdict: a red files
    /// its own urgent item naming the trains since the last green, and a
    /// lost one is relaunched by the conductor. Neither is a car `main`
    /// awaiting rework.
    #[test]
    fn a_main_gate_is_no_car_in_the_garage_or_limbo() {
        let mut red = gate_run_on("main", 3);
        red.metadata["main_gate"] = json!(true);
        let mut lost = gate_run_on("main", 2);
        lost.metadata["main_gate"] = json!(true);
        let failed = || verdict_step("failed", json!([{"name": "test", "result": "fail"}]));
        let reds = vec![(red, vec![failed()])];
        assert!(
            garage(&reds, &[]).is_empty(),
            "main's red is main's, not a car's"
        );
        let losts = vec![(lost, vec![verdict_step("lost", json!([]))])];
        assert!(limbo(&losts, &[]).is_empty());
    }

    /// Backlog 8d7d0a2b. A WITHDRAWN run never ran — it was stood down
    /// before any pod existed — so it is no newer word about its branch
    /// than the run before it. Taken as the latest it would draw the
    /// branch nowhere (neither lane claims the word) and hide a real red
    /// under a run that judged nothing; and alone it is no car awaiting
    /// anything.
    #[test]
    fn a_withdrawn_run_is_not_the_latest_word_about_its_branch() {
        let runs = vec![
            (
                gate_run_on("feat/x", 3),
                vec![verdict_step(
                    "failed",
                    json!([{"name": "test", "result": "fail"}]),
                )],
            ),
            (
                gate_run_on("feat/x", 4),
                vec![verdict_step("withdrawn", json!([]))],
            ),
            (
                gate_run_on("feat/y", 4),
                vec![verdict_step("withdrawn", json!([]))],
            ),
        ];
        assert_eq!(
            garage(&runs, &[])
                .iter()
                .map(|c| c.branch.as_str())
                .collect::<Vec<_>>(),
            vec!["feat/x"],
            "the red a withdrawal followed is still the branch's word"
        );
        assert!(
            limbo(&runs, &[]).is_empty(),
            "a withdrawal is not a run nobody judged — it is no run at all"
        );
    }

    /// Backlog c9c48222, measured 2026-10-17: 14 of the garage's 17 reds
    /// were SUPERSEDED — a successor branch carrying the same work had
    /// landed — and no car ever existed on their names to settle them.
    /// `boss gate --retire` records the successor on the run as
    /// `superseded_by`; a branch whose LATEST run carries it awaits
    /// nothing, in either lane, and an older red of the same name does
    /// not resurface behind it. A newer run on the name is a fresh word
    /// and is judged as any other.
    #[test]
    fn a_red_retired_as_superseded_leaves_the_garage_and_limbo() {
        let red = |branch: &str, day: u32| {
            (
                gate_run_on(branch, day),
                vec![verdict_step(
                    "failed",
                    json!([{"name": "test", "result": "fail"}]),
                )],
            )
        };
        let retired = |(mut g, steps): (Job, Vec<Step>)| {
            g.metadata["superseded_by"] = json!("car 1a2b3c4d (feat/x-2, landed)");
            (g, steps)
        };
        let lost = (
            gate_run_on("fix/lost", 4),
            vec![verdict_step("lost", json!([]))],
        );
        let runs = vec![
            red("feat/x", 3),
            retired(red("feat/x", 4)),
            retired(red("feat/y", 4)),
            red("feat/y", 5),
            red("feat/z", 4),
            retired(lost),
        ];
        assert_eq!(
            garage(&runs, &[])
                .iter()
                .map(|c| c.branch.as_str())
                .collect::<Vec<_>>(),
            vec!["feat/y", "feat/z"],
            "a superseded red awaits nothing, and the red before it stays retired with it; \
             a newer red on the name is its own word"
        );
        assert!(
            limbo(&runs, &[]).is_empty(),
            "a never-judged run retired as superseded leaves the gate exit too"
        );
    }

    /// 2026-09-04: every one of the garage's three entries was landed
    /// work. A car fixed by re-railing onto a fresh branch, or squash-
    /// merged and its branch deleted, never re-gates under the old name —
    /// so its last red run sits there forever and the rework queue fills
    /// with ghosts nobody can act on.
    #[test]
    fn a_branch_whose_car_settled_leaves_the_garage() {
        let runs = vec![(
            gate_run_on("feat/x", 3),
            vec![verdict_step(
                "failed",
                json!([{"name": "test", "result": "fail"}]),
            )],
        )];
        assert!(
            garage(&runs, &["feat/x".to_string()]).is_empty(),
            "a settled car is finished work, not work awaiting rework"
        );
        // ... and the same red WITHOUT a settled car still garages: red
        // never parks, so a red branch with no car is the ordinary case
        // the garage exists to show.
        assert_eq!(garage(&runs, &[]).len(), 1);
    }

    /// Backlog 730c3985, measured 2026-12-24: of 24 garage reds, 11
    /// belonged to a backlog item that had CLOSED — done another way,
    /// folded, or declined. A red never parks, so no car settles it, and
    /// none records a landed successor for `--retire --superseded-by`;
    /// they stood as rework nobody owed. The red's own park item settles
    /// it: closed or cancelled, the red leaves the garage and is shown
    /// apart, naming the item and its close. An item that is open, or
    /// that this read did not answer for, settles nothing.
    #[test]
    fn a_red_whose_park_item_closed_is_settled_apart_from_the_garage() {
        let red = |branch: &str, key: &str, item: &str| {
            let mut g = gate_run_on(branch, 4);
            if !key.is_empty() {
                g.metadata[key] = json!(item);
            }
            (
                g,
                vec![verdict_step(
                    "failed",
                    json!([{"name": "test", "result": "fail"}]),
                )],
            )
        };
        let item = |status: JobStatus, metadata: Value| {
            let mut j = train(vec![], metadata);
            j.kind = "backlog-item".into();
            j.status = status;
            j.closed_on = (status != JobStatus::Open)
                .then(|| chrono::NaiveDate::from_ymd_opt(2026, 12, 3).unwrap());
            j
        };
        let closed = item(
            JobStatus::Closed,
            json!({"closed_at": "2026-12-03T16:59:29Z", "outcome": "completed"}),
        );
        let cancelled = item(JobStatus::Cancelled, json!({}));
        let open = item(JobStatus::Open, json!({}));
        let unread = uuid::Uuid::new_v4().to_string();
        let runs = vec![
            red(
                "fix/item-closed",
                crate::car::PARK_BACKLOG_ITEM,
                &closed.id.to_string(),
            ),
            red(
                "fix/part-cancelled",
                crate::car::PARK_PARTIAL_ITEM,
                &cancelled.id.to_string(),
            ),
            red(
                "fix/item-open",
                crate::car::PARK_BACKLOG_ITEM,
                &open.id.to_string(),
            ),
            red("fix/item-unread", crate::car::PARK_BACKLOG_ITEM, &unread),
            red("fix/no-item", "", ""),
        ];
        let items = [closed.clone(), cancelled.clone(), open];
        let status = build_status(YardInputs {
            gate_runs: &runs,
            red_items: &items,
            ..Default::default()
        });
        assert_eq!(
            status
                .garage
                .iter()
                .map(|c| c.branch.as_str())
                .collect::<Vec<_>>(),
            vec!["fix/item-open", "fix/item-unread", "fix/no-item"],
            "an open item, an unread one and none at all leave the red awaiting rework"
        );
        let settled = &status.settled_reds;
        assert_eq!(
            settled
                .iter()
                .map(|s| s.branch.as_str())
                .collect::<Vec<_>>(),
            vec!["fix/item-closed", "fix/part-cancelled"],
            "{settled:?}"
        );
        assert_eq!(settled[0].item, closed.id.to_string());
        assert_eq!(settled[0].item_status, "closed");
        assert_eq!(
            settled[0].closed_at.as_deref(),
            Some("2026-12-03T16:59:29Z")
        );
        assert_eq!(settled[0].outcome.as_deref(), Some("completed"));
        assert_eq!(settled[0].packet_id, runs[0].0.id.to_string());
        assert_eq!(settled[0].failed_check.as_deref(), Some("test"));
        // No stamp on the item: its close date is the instant it has.
        assert_eq!(settled[1].item_status, "cancelled");
        assert_eq!(settled[1].closed_at.as_deref(), Some("2026-12-03"));
        assert_eq!(settled[1].outcome, None);
        // The ids to read are every red's item, so the handler can ask.
        let mut wanted = garage_item_ids(&runs, &[]);
        wanted.sort();
        let mut expected = vec![
            closed.id.to_string(),
            cancelled.id.to_string(),
            items[2].id.to_string(),
            unread,
        ];
        expected.sort();
        assert_eq!(wanted, expected);
    }

    /// Backlog 79d580a6, measured 2026-09-26: the garage held
    /// fix/the-estate-alarm-reads-each-hosts-own-series (red since 04:13Z)
    /// while its car had been repointed by `boss rerail` onto the
    /// `-rerail` branch and had since merged and been proven. The car
    /// records the name it left in `rerail_origins`; the settled set read
    /// only `branch`. A car that moved off a name leaves its old red
    /// awaiting nothing — the moment it moves, open or closed.
    #[test]
    fn a_branch_a_car_rerailed_off_leaves_the_garage_and_limbo() {
        let red = |branch: &str| {
            (
                gate_run_on(branch, 4),
                vec![verdict_step(
                    "failed",
                    json!([{"name": "test", "result": "fail"}]),
                )],
            )
        };
        let lost = |branch: &str| {
            (
                gate_run_on(branch, 4),
                vec![verdict_step("lost", json!([]))],
            )
        };
        let origins = |branch: &str| json!([{ "branch": branch, "head": "e16708f69bc5b0a0a3f4bd1572f9db6dec76e7c8" }]);
        // An OPEN car, rerailed off fix/x onto fix/x-rerail.
        let (mut open_car, _) = car("fix/x-rerail", review(json!({})));
        open_car.metadata["rerail_origins"] = origins("fix/x");
        // A CLOSED car, rerailed off fix/y, merged.
        let (mut closed_car, _) = car("fix/y-rerail", review(json!({})));
        closed_car.status = JobStatus::Closed;
        closed_car.metadata["rerail_origins"] = origins("fix/y");
        // An open car never rerailed: its own branch is NOT settled.
        let (plain, _) = car("fix/z", review(json!({})));

        let settled = settled_car_branches(&[open_car, closed_car, plain]);
        let runs = vec![red("fix/x"), red("fix/y"), red("fix/z"), lost("fix/w")];
        assert_eq!(
            garage(&runs, &settled)
                .iter()
                .map(|c| c.branch.as_str())
                .collect::<Vec<_>>(),
            vec!["fix/z"],
            "a name a car moved off awaits nothing; an open car's own red still garages"
        );
        let lost_runs = vec![lost("fix/x"), lost("fix/y"), lost("fix/w")];
        assert_eq!(
            limbo(&lost_runs, &settled)
                .iter()
                .map(|c| c.branch.as_str())
                .collect::<Vec<_>>(),
            vec!["fix/w"],
            "nor does it stand at the gate exit"
        );
    }

    /// The settled set's first half, unchanged: a CLOSED car's own branch
    /// is settled, an open car's is not, and a car with no branch adds
    /// nothing (never an empty string that would match nothing anyway).
    #[test]
    fn a_closed_cars_own_branch_is_settled_and_an_open_ones_is_not() {
        let (mut closed, _) = car("fix/done", review(json!({})));
        closed.status = JobStatus::Closed;
        let (open, _) = car("fix/live", review(json!({})));
        let (mut nameless, _) = car("", review(json!({})));
        nameless.metadata = json!({});
        nameless.status = JobStatus::Closed;
        assert_eq!(
            settled_car_branches(&[closed, open, nameless]),
            vec!["fix/done".to_string()]
        );
    }

    /// Train #198, 2026-09-04: merged and deployed at 17:10:17Z, still at
    /// `converged` at 19:31Z — 2h21m against a 2h policy — and the board
    /// showed it healthy, because `stalled_since` is stamped by the
    /// conductor's reconcile and the conductor was what was down.
    #[test]
    fn a_train_standing_still_past_the_window_is_stalled_without_the_conductor() {
        let steps = vec![done(DEPLOYED.slug, DEPLOYED.title, "2026-09-04T17:10:17Z")];
        let job = train(vec![], json!({}));
        let past = chrono::DateTime::parse_from_rfc3339("2026-09-04T17:31:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        match block_of(&job, &steps, TrainPhase::Converging, Some(past), None) {
            Some(TrainBlock::Stalled { since }) => assert!(since.starts_with("2026-09-04T17:10")),
            other => panic!("a train past its stall window must look troubled, got {other:?}"),
        }
        // Deadline BEFORE the last completion: it moved recently enough.
        let fresh = chrono::DateTime::parse_from_rfc3339("2026-09-04T17:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        assert_eq!(
            block_of(&job, &steps, TrainPhase::Converging, Some(fresh), None),
            None
        );
        // An arrived train is never stalled, however long ago it landed.
        assert_eq!(
            block_of(&job, &steps, TrainPhase::Arrived, Some(past), None),
            None
        );
    }

    /// Two gate-runs whose pods were evicted sat in the gates section for
    /// 17 hours on 2026-09-04, drawn exactly like live ones, while their
    /// branches had already landed.
    #[test]
    fn a_gate_run_older_than_the_job_deadline_is_stale() {
        let mut g = gate_run_on("feat/x", 3);
        g.metadata = json!({ "branch": "feat/x", "opened_at": "2026-09-03T20:00:00Z" });
        let runs = vec![(g, vec![in_flight_step()])];
        let now = chrono::DateTime::parse_from_rfc3339("2026-09-04T13:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let out = gates(&runs, 3, Some(now));
        assert!(out.active[0].stale, "17h active is past any gate deadline");

        // Inside the deadline it is simply a gate that is running.
        let soon = chrono::DateTime::parse_from_rfc3339("2026-09-03T21:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        assert!(!gates(&runs, 3, Some(soon)).active[0].stale);
        // No clock: no claim either way.
        assert!(!gates(&runs, 3, None).active[0].stale);
    }

    #[test]
    fn an_active_gate_reads_since_as_the_opened_at_instant() {
        // The gate bay needs an instant to draw elapsed time; the
        // packet's `opened_at` is that instant, verbatim.
        let mut g = gate_run_on("feat/x", 3);
        g.metadata = json!({ "branch": "feat/x", "opened_at": "2026-09-03T11:40:00Z" });
        let out = gates(&[(g, vec![in_flight_step()])], 3, None);
        assert_eq!(out.active[0].since, "2026-09-03T11:40:00Z");

        // A stamp that is not an instant is no stamp: the date stands.
        let mut bad = gate_run_on("feat/y", 3);
        bad.metadata = json!({ "branch": "feat/y", "opened_at": "yesterday-ish" });
        let out = gates(&[(bad, vec![in_flight_step()])], 3, None);
        assert_eq!(out.active[0].since, "2026-09-03");
    }

    #[test]
    fn the_garage_reads_since_as_the_opened_at_instant_too() {
        let mut g = gate_run_on("feat/broken", 3);
        g.metadata = json!({ "branch": "feat/broken", "opened_at": "2026-09-03T11:40:00Z" });
        let runs = vec![(
            g,
            vec![verdict_step(
                "failed",
                json!([{"name": "test", "result": "fail"}]),
            )],
        )];
        assert_eq!(garage(&runs, &[])[0].since, "2026-09-03T11:40:00Z");
    }

    #[test]
    fn a_branch_that_regated_green_leaves_the_garage() {
        // Day 2 red, day 3 green for the SAME branch: fixed, so absent.
        let runs = vec![
            (
                gate_run_on("feat/x", 2),
                vec![verdict_step(
                    "failed",
                    json!([{"name": "test", "result": "fail"}]),
                )],
            ),
            (
                gate_run_on("feat/x", 3),
                vec![verdict_step("green", json!([]))],
            ),
        ];
        assert!(
            garage(&runs, &[]).is_empty(),
            "a later green for the same branch clears the red"
        );
    }

    #[test]
    fn a_green_then_a_later_red_puts_the_branch_in_the_garage() {
        // The reverse order: latest is red, so it IS garaged.
        let runs = vec![
            (
                gate_run_on("feat/x", 2),
                vec![verdict_step("green", json!([]))],
            ),
            (
                gate_run_on("feat/x", 3),
                vec![verdict_step(
                    "failed",
                    json!([{"name": "fmt", "result": "fail"}]),
                )],
            ),
        ];
        let g = garage(&runs, &[]);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].failed_check.as_deref(), Some("fmt"));
    }

    #[test]
    fn a_red_with_no_named_check_still_garages_without_a_check() {
        // A judged red that names no failing check (a receipt with no
        // `checks`, a runner that failed outside a check) — the garage
        // row shows the branch anyway. `failed`, not `lost`: a lost run
        // was never judged and does not garage.
        let runs = vec![(
            gate_run_on("feat/x", 3),
            vec![verdict_step("failed", json!([]))],
        )];
        let g = garage(&runs, &[]);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].failed_check, None);
    }

    #[test]
    fn two_runs_on_one_day_are_ordered_by_instant_not_by_id() {
        // A branch gated red at 05:14 and green at 05:29 the same day.
        // `opened_on` has day resolution, so the two tie on it, and the
        // packet-id tiebreak is a random UUID — here rigged so the RED
        // run's id sorts higher. The later INSTANT must win: the branch
        // was fixed and re-gated, it is not awaiting rework. Measured
        // 2026-09-05: feat/the-ci-host-check-is-live sat in the garage
        // after its second gate went green.
        let mut red = gate_run_on("feat/the-ci-host-check-is-live", 5);
        red.id = boss_core::job::JobId::from_uuid(
            uuid::Uuid::parse_str("ffffffff-ffff-4fff-8fff-ffffffffffff").unwrap(),
        );
        red.metadata["opened_at"] = json!("2026-09-05T05:14:00Z");
        let mut green = gate_run_on("feat/the-ci-host-check-is-live", 5);
        green.id = boss_core::job::JobId::from_uuid(
            uuid::Uuid::parse_str("00000000-0000-4000-8000-000000000000").unwrap(),
        );
        green.metadata["opened_at"] = json!("2026-09-05T05:29:00Z");
        let runs = vec![
            (red, vec![verdict_step("failed", json!([]))]),
            (green, vec![verdict_step("green", json!([]))]),
        ];
        assert!(
            garage(&runs, &[]).is_empty(),
            "the later instant is the latest run"
        );
        // And the other way round: green first, red later — garaged.
        let mut green2 = gate_run_on("feat/y", 5);
        green2.metadata["opened_at"] = json!("2026-09-05T05:14:00Z");
        let mut red2 = gate_run_on("feat/y", 5);
        red2.metadata["opened_at"] = json!("2026-09-05T05:29:00Z");
        let runs = vec![
            (green2, vec![verdict_step("green", json!([]))]),
            (red2, vec![verdict_step("failed", json!([]))]),
        ];
        assert_eq!(garage(&runs, &[]).len(), 1);
    }

    #[test]
    fn a_lost_run_is_not_a_red_and_leaves_the_garage() {
        // The reaper settles a dead runner as `lost`: NO VERDICT WAS
        // PRODUCED. That says nothing about the branch — it was never
        // judged — so it is not rework awaiting a fix. Measured
        // 2026-09-05: fix/lean-ci-builds sat in the garage on a lost
        // run while its head was reachable from main.
        let runs = vec![(
            gate_run_on("fix/lean-ci-builds", 4),
            vec![verdict_step("lost", json!([]))],
        )];
        assert!(
            garage(&runs, &[]).is_empty(),
            "a lost run is unknown, not red"
        );
        let runs = vec![(
            gate_run_on("fix/x", 4),
            vec![verdict_step("unreadable", json!([]))],
        )];
        assert!(
            garage(&runs, &[]).is_empty(),
            "an unreadable run is unknown, not red"
        );
    }

    /// …and an unjudged run is not NOTHING either: it stands at the gate
    /// exit, on its own siding, waiting to be re-gated. The web lens
    /// drew this lane from its own gate-run window until 2026-09-10;
    /// served here it is the same partition of the same grouping the
    /// garage reads, so a branch can never be on both sidings.
    #[test]
    fn an_unjudged_run_stands_at_the_gate_exit() {
        let mut g = gate_run_on("fix/lean-ci-builds", 4);
        g.metadata["sha"] = json!("c0ffee");
        let id = g.id.to_string();
        let runs = vec![(g, vec![verdict_step("lost", json!([]))])];
        assert_eq!(
            limbo(&runs, &[]),
            vec![LimboCar {
                branch: "fix/lean-ci-builds".into(),
                verdict: "lost".into(),
                since: "2026-09-04".into(),
                packet_id: id,
                sha: Some("c0ffee".into()),
            }]
        );
        // An unreadable receipt is the same kind of unknown.
        let runs = vec![(
            gate_run_on("fix/x", 4),
            vec![verdict_step("unreadable", json!([]))],
        )];
        assert_eq!(limbo(&runs, &[])[0].verdict, "unreadable");
        // A judged run is the garage's business, not limbo's; and a
        // branch whose car settled has left the floor entirely.
        let judged = vec![(
            gate_run_on("fix/red", 4),
            vec![verdict_step("failed", json!([]))],
        )];
        assert!(limbo(&judged, &[]).is_empty());
        let settled = vec![(
            gate_run_on("fix/gone", 4),
            vec![verdict_step("lost", json!([]))],
        )];
        assert!(limbo(&settled, &["fix/gone".to_string()]).is_empty());
    }

    /// A REFUSAL STANDS AT THE GATE EXIT TOO, and in neither of the
    /// other two places (backlog ff5b9634). Until the verdict enum had
    /// the word, a refusal could only be filed as `lost` and landed
    /// here by accident of that; now that the runner can say `refused`,
    /// the lane has to claim it deliberately or the branch falls
    /// between the garage and limbo and is drawn NOWHERE — worse than
    /// the defect, because a car nobody can see is a car nobody
    /// re-gates. A refusal judged nothing about the tree, exactly like
    /// a `lost` run; the only difference is that this one said so out
    /// loud and carries a reason.
    #[test]
    fn a_refused_run_stands_at_the_gate_exit_and_is_not_rework() {
        let runs = vec![(
            gate_run_on("fix/the-lint-could-not-answer", 4),
            vec![verdict_step("refused", json!([]))],
        )];
        assert!(
            garage(&runs, &[]).is_empty(),
            "a refusal judged nothing about the branch, so it is not rework"
        );
        assert_eq!(
            limbo(&runs, &[])
                .iter()
                .map(|c| (c.branch.as_str(), c.verdict.as_str()))
                .collect::<Vec<_>>(),
            vec![("fix/the-lint-could-not-answer", "refused")],
            "a refused run is unjudged, and the gate exit is where unjudged runs stand"
        );
    }

    /// A branch being re-gated right now is in the SLOTS, not at the
    /// gate exit: the in-flight run is its latest state and has no
    /// verdict to read.
    #[test]
    fn a_branch_regating_after_a_lost_run_is_not_in_limbo() {
        let runs = vec![
            (
                gate_run_on("fix/x", 4),
                vec![verdict_step("lost", json!([]))],
            ),
            (gate_run_on("fix/x", 5), vec![in_flight_step()]),
        ];
        assert!(limbo(&runs, &[]).is_empty());
    }

    #[test]
    fn a_branch_being_regated_right_now_is_a_slot_not_the_garage() {
        // Day 2 red, day 3 IN FLIGHT (no verdict). The latest run has no
        // terminal verdict, so the branch is not garaged — it is being
        // reworked, and shows in the slots instead.
        let runs = vec![
            (
                gate_run_on("feat/x", 2),
                vec![verdict_step(
                    "failed",
                    json!([{"name": "test", "result": "fail"}]),
                )],
            ),
            (gate_run_on("feat/x", 3), vec![in_flight_step()]),
        ];
        assert!(
            garage(&runs, &[]).is_empty(),
            "an in-flight retry is not garaged"
        );
        assert_eq!(gates(&runs, 3, None).active.len(), 1, "it occupies a slot");
    }

    #[test]
    fn the_garage_is_sorted_by_branch() {
        let runs = vec![
            (
                gate_run_on("feat/z", 3),
                vec![verdict_step(
                    "failed",
                    json!([{"name": "a", "result": "fail"}]),
                )],
            ),
            (
                gate_run_on("feat/a", 3),
                vec![verdict_step(
                    "failed",
                    json!([{"name": "b", "result": "fail"}]),
                )],
            ),
        ];
        let branches: Vec<String> = garage(&runs, &[])
            .iter()
            .map(|c| c.branch.clone())
            .collect();
        assert_eq!(branches, vec!["feat/a".to_string(), "feat/z".to_string()]);
    }

    // ---- the whole payload ----

    #[test]
    fn build_status_names_the_block_computes_the_predicate_and_limits_recents() {
        // One blocked train, a dock of two, a depth+clock cadence, one
        // arrived and one cancelled recent, one stranded green.
        let blocked_steps = vec![
            done("merged", "Merged into main", "2026-09-03T06:45:00Z"),
            step(
                "deployed",
                "Deployed to the playground",
                StepStatus::Ready,
                json!({ "deploy_blocked": "tree busy", "deploy_blocked_since": "2026-09-03T06:46:00Z" }),
            ),
        ];
        let open = vec![(train(vec![], json!({})), blocked_steps)];

        let arrived = (
            train(vec![], json!({})),
            vec![
                done(
                    "collect",
                    "Collect what is ready to board",
                    "2026-09-03T05:00:00Z",
                ),
                done("arrived", "Train arrived", "2026-09-03T05:30:00Z"),
            ],
        );
        let cancelled = (train(vec![], json!({ "outcome": "cancelled" })), vec![]);
        let closed = vec![arrived, cancelled];

        let mut dock_a = train(vec![], json!({ "branch": "feat/a" }));
        dock_a.kind = "ship-a-change".into();
        let mut dock_b = train(vec![], json!({ "branch": "feat/b" }));
        dock_b.kind = "ship-a-change".into();
        let dock = vec![(dock_a, vec![]), (dock_b, vec![])];

        let mut depth = rule("queue-depth");
        depth.min_dock_depth = Some(4);
        let mut clock = rule("clock");
        clock.at_times = Some(json!(["06:00", "18:00"]));
        let rules = vec![depth, clock];

        let policy = DeliveryPolicyRow {
            name: "train-conductor".into(),
            version: 1,
            max_red_trains: 2,
            stall_hours: 6,
            consist_budget_secs: 600,
            consist_output_budget: 2000,
            consist_files_named: 5,
            skip_reason_file_budget: 200,
            blip_cause_budget: 200,
            ci_host_floor_gb: 10,
            gate_queue_owner: crate::delivery::legacy_gate_queue_owner(),
            car_gate_age_bound_mins: crate::delivery::DEFAULT_CAR_GATE_AGE_BOUND_MINS,
            held_review_bound: crate::delivery::DEFAULT_HELD_REVIEW_BOUND,
            gate_queue_floor: crate::delivery::DEFAULT_GATE_QUEUE_FLOOR,
            channels: serde_json::Value::Null,
        };

        let stranded_run = (gate_run("feat/stranded", json!({})), vec![green_step()]);

        let status = build_status(YardInputs {
            open_trains: &open,
            closed_trains: &closed,
            dock_cars: &dock,
            rules: &rules,
            policy: Some(&policy),
            gate_bays: Some(3),
            gate_runs: &[stranded_run],
            car_branches: &["feat/a".into(), "feat/b".into()],
            now: fixed_now(),
            ..Default::default()
        });

        // The block is named, prominently, on the train row.
        assert_eq!(status.trains.len(), 1);
        assert!(matches!(
            status.trains[0].block,
            Some(TrainBlock::DeployBlocked { .. })
        ));

        // The boarding predicate is computed from the live rules + depth.
        assert_eq!(status.boarding.dock_threshold, Some(4));
        assert_eq!(status.boarding.dock_depth, Some(2));
        assert_eq!(status.boarding.threshold_met, Some(false));
        assert_eq!(status.boarding.at_times, vec!["06:00", "18:00"]);

        // The dock carries both cars.
        assert_eq!(status.dock.len(), 2);

        // Recent outcomes are read, not guessed.
        assert_eq!(status.recent.len(), 2);
        assert_eq!(status.recent[0].outcome, "arrived");
        assert_eq!(status.recent[0].journey_seconds, Some(1800));
        assert_eq!(status.recent[1].outcome, "cancelled");

        // The stranded green shows (its branch is not a car).
        assert_eq!(stranded_branches(&status.stranded), vec!["feat/stranded"]);

        // The policy thresholds come from the registry row.
        assert_eq!(status.policy.stall_hours, Some(6));
        assert_eq!(status.policy.max_red_trains, Some(2));

        // Gate capacity is the gates station's bays, drawn as slots —
        // not a constant. The one gate-run here is green, so it occupies
        // no slot and garages nothing.
        assert_eq!(status.gates.capacity, 3);
        assert!(status.gates.active.is_empty());
        assert!(status.garage.is_empty());
    }

    #[test]
    fn no_gates_row_draws_the_compiled_gate_capacity() {
        // With no gates row read the page shows the same bound a gate
        // obeys against an unreachable registry — never a fabricated
        // number.
        let status = build_status(YardInputs {
            now: fixed_now(),
            ..Default::default()
        });
        assert_eq!(status.gates.capacity, crate::stations::COMPILED_GATE_BAYS);
    }

    /// The policy no longer sizes the gates (item 0a78f8f8): a policy
    /// row with no gates row read draws the compiled bays, and a gates
    /// row draws its own bays whatever the policy says.
    #[test]
    fn the_gate_capacity_is_the_gates_bays_not_the_policy() {
        let policy = DeliveryPolicyRow {
            name: "train-conductor".into(),
            version: 12,
            max_red_trains: 2,
            stall_hours: 6,
            consist_budget_secs: 600,
            consist_output_budget: 2000,
            consist_files_named: 5,
            skip_reason_file_budget: 200,
            blip_cause_budget: 200,
            ci_host_floor_gb: 10,
            gate_queue_owner: crate::delivery::legacy_gate_queue_owner(),
            car_gate_age_bound_mins: crate::delivery::DEFAULT_CAR_GATE_AGE_BOUND_MINS,
            held_review_bound: crate::delivery::DEFAULT_HELD_REVIEW_BOUND,
            gate_queue_floor: crate::delivery::DEFAULT_GATE_QUEUE_FLOOR,
            channels: serde_json::Value::Null,
        };
        let status = |gate_bays| {
            build_status(YardInputs {
                policy: Some(&policy),
                gate_bays,
                now: fixed_now(),
                ..Default::default()
            })
        };
        assert_eq!(
            status(None).gates.capacity,
            crate::stations::COMPILED_GATE_BAYS
        );
        assert_eq!(status(Some(5)).gates.capacity, 5);
    }

    #[test]
    fn build_status_fills_the_slots_and_the_garage_from_the_gate_runs() {
        // One in-flight gate (a slot) and one red (the garage), plus a
        // gates row sizing the capacity to 4.
        let in_flight = (gate_run_on("feat/gating", 3), vec![in_flight_step()]);
        let red = (
            gate_run_on("feat/broken", 3),
            vec![verdict_step(
                "failed",
                json!([{"name": "test", "result": "fail"}]),
            )],
        );
        let policy = DeliveryPolicyRow {
            name: "train-conductor".into(),
            version: 1,
            max_red_trains: 2,
            stall_hours: 6,
            consist_budget_secs: 600,
            consist_output_budget: 2000,
            consist_files_named: 5,
            skip_reason_file_budget: 200,
            blip_cause_budget: 200,
            ci_host_floor_gb: 10,
            gate_queue_owner: crate::delivery::legacy_gate_queue_owner(),
            car_gate_age_bound_mins: crate::delivery::DEFAULT_CAR_GATE_AGE_BOUND_MINS,
            held_review_bound: crate::delivery::DEFAULT_HELD_REVIEW_BOUND,
            gate_queue_floor: crate::delivery::DEFAULT_GATE_QUEUE_FLOOR,
            channels: serde_json::Value::Null,
        };
        let status = build_status(YardInputs {
            policy: Some(&policy),
            gate_bays: Some(4),
            gate_runs: &[in_flight, red],
            now: fixed_now(),
            ..Default::default()
        });
        assert_eq!(status.gates.capacity, 4);
        assert_eq!(status.gates.active.len(), 1);
        assert_eq!(status.gates.active[0].branch, "feat/gating");
        assert_eq!(status.garage.len(), 1);
        assert_eq!(status.garage[0].branch, "feat/broken");
        assert_eq!(status.garage[0].failed_check.as_deref(), Some("test"));
    }

    #[test]
    fn recents_are_capped_at_the_limit() {
        let many: Vec<(Job, Vec<Step>)> = (0..RECENT_LIMIT + 5)
            .map(|_| (train(vec![], json!({ "outcome": "arrived" })), vec![]))
            .collect();
        let status = build_status(YardInputs {
            closed_trains: &many,
            now: fixed_now(),
            ..Default::default()
        });
        assert_eq!(status.recent.len(), RECENT_LIMIT);
    }

    /// BOTH RECEIPT SHAPES, because both are on real cars.
    ///
    /// The gate runner used to reduce `infra/gate.sh`'s account of a run
    /// to `{verdict, head, mode, fails}` before reporting it, so every
    /// receipt written before 2026-09-09 names its failures in `fails`
    /// and carries no `checks` at all — which means this reader, written
    /// against `checks`, returned None for every gate-run that ever ran.
    /// The runner now reports the whole receipt and `checks` is the
    /// primary record (it carries each check's result AND its duration);
    /// `fails` stays readable because landed cars are not rewritten.
    #[test]
    fn a_four_field_receipt_still_names_its_failing_checks() {
        let raw = serde_json::to_string(&json!({
            "verdict": "failed",
            "head": "e16708f69bc5b0a0a3f4bd1572f9db6dec76e7c8",
            "mode": "full",
            "fails": ["clippy", "test"],
        }))
        .unwrap();
        let steps = vec![step(
            "record-verdict",
            "Record the receipt",
            StepStatus::Completed,
            json!({ "verdict": "failed", "receipt": raw }),
        )];
        assert_eq!(failing_check(&steps).as_deref(), Some("clippy, test"));
    }

    /// A wide receipt names them from `checks`, ignoring the durations
    /// and every other field it now carries.
    #[test]
    fn a_wide_receipt_names_its_failing_checks_from_checks() {
        let raw = serde_json::to_string(&json!({
            "verdict": "failed",
            "mode": "full",
            "scope": "",
            "head": "e16708f69bc5b0a0a3f4bd1572f9db6dec76e7c8",
            "dirty": false,
            "host": "gate-runner-abc",
            "ci": true,
            "free_gb": 91,
            "unverifiable": [],
            "report": { "attempts": 4, "waited_s": 63, "sor_unreachable": true },
            "checks": [
                { "name": "fmt", "result": "pass", "seconds": 3 },
                { "name": "clippy", "result": "fail", "seconds": 44 },
                { "name": "test", "result": "fail", "seconds": 812 },
            ],
        }))
        .unwrap();
        let steps = vec![step(
            "record-verdict",
            "Record the receipt",
            StepStatus::Completed,
            json!({ "verdict": "failed", "receipt": raw }),
        )];
        assert_eq!(failing_check(&steps).as_deref(), Some("clippy, test"));
    }

    /// A REFUSAL NAMES NO FAILING CHECK, AND STILL SAYS WHY (backlog
    /// bd4e8fb1; gate-run 924b4cbe's shape). `check_lint` rewrites the
    /// entry of a lint that could not answer to `result: refused`
    /// exactly so a reader counting failures does not count it — the
    /// branch failed nothing. The garage keeps the whole story anyway:
    /// `failed_line` falls back to the receipt's only excerpt, which is
    /// the lint's own CANNOT ANSWER line and names it.
    #[test]
    fn a_refused_check_names_no_failure_and_the_line_still_says_why() {
        let raw = serde_json::to_string(&json!({
            "verdict": "refused",
            "refused_because": "pre-flight lint a-car-stays-under-the-edit-level could not answer (exit 3)",
            "head": "e16708f69bc5b0a0a3f4bd1572f9db6dec76e7c8",
            "checks": [
                { "name": "fmt", "result": "pass", "seconds": 3 },
                { "name": "a-car-stays-under-the-edit-level", "result": "refused", "seconds": 0 },
            ],
            "fails_excerpt": {
                "a-car-stays-under-the-edit-level":
                    "a-car-stays-under-the-edit-level: CANNOT ANSWER - the edit-level endpoint answered HTTP 000",
            },
        }))
        .unwrap();
        let steps = vec![step(
            "record-verdict",
            "Record the receipt",
            StepStatus::Completed,
            json!({ "verdict": "failed", "receipt": raw }),
        )];
        assert_eq!(
            failing_check(&steps),
            None,
            "a check that could not answer is not a failure of the branch"
        );
        let line = failed_line(&steps).expect("the refusal's own words are still carried");
        assert!(line.contains("a-car-stays-under-the-edit-level"), "{line}");
        assert!(line.contains("CANNOT ANSWER"), "{line}");
    }

    // ---- the ETA on a train in flight ----
    //
    // MEASURED 2026-09-10 against the live record (1,014 pr-trains):
    // 696 cancelled, 254 arrived, 143 of those with a readable
    // `board_to_merge_s`, 105 with a readable merge→arrival leg.
    // board→merge p10/median/p90 = 890 / 1206 / 1709s; merge→arrival =
    // 589 / 1183 / 4799s. The fixtures below are shaped to those.

    /// An arrived train as the conductor records one: `outcome` stamped,
    /// the arrival report's timings, and the server's `closed_at`.
    fn arrived(board_to_merge_s: i64, merge_to_arrival_s: i64) -> Job {
        let merged = at("2026-09-04T10:00:00Z");
        let closed = merged + chrono::Duration::seconds(merge_to_arrival_s);
        let mut j = train(vec![], json!({}));
        j.status = JobStatus::Closed;
        j.metadata = json!({
            "outcome": "arrived",
            "closed_at": closed.to_rfc3339(),
            "arrival_report": {
                "timings": {
                    "board_to_merge_s": board_to_merge_s,
                    "merged_at": merged.to_rfc3339(),
                    // Measured null on ALL 143 arrived trains — the
                    // fixture carries the same hole the record has, so a
                    // reader that leans on them fails here.
                    "total_s": null,
                    "arrived_at": null,
                }
            }
        });
        j
    }

    /// The same arrival, carrying `n` cars.
    fn with_cars(mut j: Job, n: usize) -> Job {
        let cars: Vec<Value> = (0..n).map(|i| json!(format!("car-{i}"))).collect();
        j.metadata["boarded_jobs"] = json!(cars);
        j
    }

    /// A refused board: the consist check turned it away, so the Job
    /// opened, cancelled, carried no cars and measured nothing. 696 of
    /// the 1,014 pr-trains on record are this.
    fn refused() -> Job {
        let mut j = train(vec![], json!({}));
        j.status = JobStatus::Closed;
        j.metadata = json!({
            "outcome": "cancelled",
            "closed_at": "2026-09-04T10:00:00Z",
            "boarded_jobs": [],
        });
        j
    }

    /// A population big enough to measure: `n` arrivals spread across
    /// the measured range, so p10 < median < p90 are distinct.
    fn population(n: usize) -> Vec<Job> {
        (0..n)
            .map(|i| {
                let k = i64::try_from(i).unwrap_or(0);
                arrived(900 + k * 100, 600 + k * 100)
            })
            .collect()
    }

    fn pre_merge_steps(boarded: &str) -> Vec<Step> {
        vec![
            done("collect", "Collect what is ready to board", boarded),
            done("pr", "Open the batched PR", boarded),
            step("ci", "CI verdict", StepStatus::Active, json!({})),
            step("merged", "Merged into main", StepStatus::Ready, json!({})),
        ]
    }

    fn post_merge_steps(boarded: &str, merged: &str) -> Vec<Step> {
        vec![
            done("collect", "Collect what is ready to board", boarded),
            done("pr", "Open the batched PR", boarded),
            done("ci", "CI verdict", merged),
            done("merged", "Merged into main", merged),
            step(
                "deployed",
                "Deployed to the playground",
                StepStatus::Ready,
                json!({}),
            ),
            step(
                "converged",
                "Cluster converged",
                StepStatus::Pending,
                json!({}),
            ),
        ]
    }

    /// THE TRAP. A board the consist check refused still opened a
    /// pr-train Job and cancelled it, so the recent population is mostly
    /// zero-length cancellations — at one point every row of page one.
    /// A sample taken on RECENCY would hand an operator a confident
    /// near-instant ETA. The population is chosen by OUTCOME, so a pile
    /// of refusals measures nothing and the field says so.
    #[test]
    fn a_pile_of_refused_boards_measures_nothing() {
        let noise: Vec<Job> = (0..200).map(|_| refused()).collect();
        let basis = eta_basis(&noise);
        assert_eq!(
            basis,
            EtaBasis::Thin {
                arrivals: 0,
                measurable: 0
            },
            "200 cancelled trains are 0 arrivals, not a 0-second journey"
        );
        let eta = train_eta(
            &pre_merge_steps("2026-09-04T11:55:00Z"),
            &basis,
            fixed_now(),
        );
        match eta {
            TrainEta::Unknown { reason } => assert!(
                reason.contains("0 arrived"),
                "the reason must name the population it found: {reason}"
            ),
            other => panic!("a pile of refusals must not yield an estimate: {other:?}"),
        }
    }

    /// And the same population mixed with a couple of real arrivals must
    /// still refuse: two measurable arrivals is an anecdote.
    #[test]
    fn a_thin_history_refuses_with_its_count() {
        let mut pop: Vec<Job> = (0..200).map(|_| refused()).collect();
        pop.extend(population(MIN_ETA_ARRIVALS - 1));
        let basis = eta_basis(&pop);
        assert_eq!(
            basis,
            EtaBasis::Thin {
                arrivals: MIN_ETA_ARRIVALS - 1,
                measurable: MIN_ETA_ARRIVALS - 1
            }
        );
        let eta = train_eta(
            &pre_merge_steps("2026-09-04T11:55:00Z"),
            &basis,
            fixed_now(),
        );
        match eta {
            TrainEta::Unknown { reason } => {
                assert!(reason.contains("9"), "name the count: {reason}");
                assert!(
                    reason.contains(&MIN_ETA_ARRIVALS.to_string()),
                    "name the floor it fell short of: {reason}"
                );
            }
            other => panic!("9 arrivals is below the floor: {other:?}"),
        }

        // One more crosses it.
        pop.push(arrived(1206, 1183));
        assert!(matches!(eta_basis(&pop), EtaBasis::Measured { .. }));
    }

    /// A pre-merge train's estimate covers BOTH legs and names that, so
    /// a reader never has to guess which leg the number measures.
    #[test]
    fn a_pre_merge_train_estimates_the_whole_journey_and_says_so() {
        let basis = eta_basis(&population(20));
        // Boarded 5 minutes before `fixed_now` (12:00:00Z).
        let eta = train_eta(
            &pre_merge_steps("2026-09-04T11:55:00Z"),
            &basis,
            fixed_now(),
        );
        let TrainEta::Estimate {
            leg,
            remaining_seconds,
            remaining_low_seconds,
            remaining_high_seconds,
            sample_size,
            overdue,
            ..
        } = eta
        else {
            panic!("20 measured arrivals must yield an estimate: {eta:?}");
        };
        assert_eq!(leg, "boarding → arrival", "the leg is named on the wire");
        assert_eq!(sample_size, 20);
        assert!(!overdue, "5 minutes in is not overdue");
        // population(20): board→merge 900..2800 step 100, merge→arrival
        // 600..2500 step 100. median index 10 → 1900 / 1600; p10 index 2
        // → 1100 / 800; p90 index 18 → 2700 / 2400.
        assert_eq!(remaining_seconds, (1900 - 300) + 1600);
        assert_eq!(remaining_low_seconds, (1100 - 300) + 800);
        assert_eq!(remaining_high_seconds, (2700 - 300) + 2400);
        assert!(
            remaining_low_seconds < remaining_seconds && remaining_seconds < remaining_high_seconds,
            "the spread must straddle the median — a point estimate over-claims"
        );
    }

    /// PHASE AWARENESS. merge→arrival measured a median of 1,183s — half
    /// the journey — so a merged train told the whole-journey figure is
    /// told roughly double what it has left. Its estimate covers the
    /// remaining leg only, measured from the MERGE stamp, and names it.
    #[test]
    fn a_merged_train_estimates_only_the_leg_it_is_on() {
        let basis = eta_basis(&population(20));
        let steps = post_merge_steps("2026-09-04T11:00:00Z", "2026-09-04T11:55:00Z");
        assert_eq!(phase_of(&steps), TrainPhase::Deploying);
        let eta = train_eta(&steps, &basis, fixed_now());
        let TrainEta::Estimate {
            leg,
            remaining_seconds,
            remaining_low_seconds,
            remaining_high_seconds,
            sample_size,
            ..
        } = eta
        else {
            panic!("expected an estimate: {eta:?}");
        };
        assert_eq!(leg, "merge → arrival");
        assert_eq!(sample_size, 20);
        // 5 minutes past the merge, against the merge→arrival leg only.
        assert_eq!(remaining_seconds, 1600 - 300);
        assert_eq!(remaining_low_seconds, 800 - 300);
        assert_eq!(remaining_high_seconds, 2400 - 300);
        // It must NOT be the whole-journey figure the pre-merge train got.
        assert!(
            remaining_seconds < (1900 - 300) + 1600,
            "a merged train has less left than a boarding one — mixing \
             the legs is what this test exists to catch"
        );
    }

    /// A train past the 90th percentile of everything measured is
    /// overdue, and says so rather than counting down below zero. "A
    /// troubled packet must look troubled" (CLAUDE.md §Diagnosis).
    #[test]
    fn a_train_past_the_measured_spread_reads_overdue() {
        let basis = eta_basis(&population(20));
        // p90 of the whole journey is 2700 + 2400 = 5100s = 85 min.
        // Boarded 3 hours before `fixed_now`.
        let eta = train_eta(
            &pre_merge_steps("2026-09-04T09:00:00Z"),
            &basis,
            fixed_now(),
        );
        let TrainEta::Estimate {
            remaining_seconds,
            overdue,
            remaining_high_seconds,
            ..
        } = eta
        else {
            panic!("expected an estimate: {eta:?}");
        };
        assert!(overdue, "3h against an 85-minute p90 is overdue");
        assert_eq!(
            remaining_seconds, 1600,
            "the elapsed leg is spent, never negative — what is left is \
             the leg not yet started"
        );
        assert_eq!(remaining_high_seconds, 2400);
    }

    /// The spread is WIDE and that is the finding, not a flaw: within one
    /// car count arrivals ranged 770s to 4,274s. A single number would
    /// over-claim, so the field publishes p10 and p90 beside the median.
    #[test]
    fn a_wide_spread_is_published_not_flattened() {
        // Ten arrivals whose board→merge spans the measured 770..7391,
        // with merge→arrival fixed so the spread is attributable.
        let pop: Vec<Job> = [770, 890, 1070, 1140, 1206, 1318, 1439, 1709, 4274, 7391]
            .into_iter()
            .map(|b| arrived(b, 1183))
            .collect();
        let EtaBasis::Measured {
            board_to_merge,
            merge_to_arrival,
        } = eta_basis(&pop)
        else {
            panic!("10 arrivals is the floor, exactly");
        };
        // n=10 → p10 index 1, median index 5, p90 index 9: three
        // distinct observations, and p10 is not the minimum.
        assert_eq!(board_to_merge.low, 890);
        assert_eq!(board_to_merge.median, 1318);
        assert_eq!(board_to_merge.high, 7391);
        assert_eq!(board_to_merge.n, 10);
        assert_eq!(merge_to_arrival.median, 1183);
        assert!(
            board_to_merge.high > board_to_merge.median * 5,
            "the tail is real — flattening it to the median would hide \
             that a train CAN take two hours"
        );
    }

    /// An arrived train is not waiting for anything, and a train whose
    /// stamps or clock cannot be read is told so — never handed a number
    /// derived from a missing instant.
    #[test]
    fn an_unreadable_train_is_told_why_not_guessed() {
        let basis = eta_basis(&population(20));

        let arrived_steps = vec![
            done(
                "collect",
                "Collect what is ready to board",
                "2026-09-04T10:00:00Z",
            ),
            done("merged", "Merged into main", "2026-09-04T10:20:00Z"),
            done(
                "deployed",
                "Deployed to the playground",
                "2026-09-04T10:30:00Z",
            ),
            done("converged", "Cluster converged", "2026-09-04T10:40:00Z"),
        ];
        match train_eta(&arrived_steps, &basis, fixed_now()) {
            TrainEta::Unknown { reason } => {
                assert!(reason.contains("arrived"), "{reason}")
            }
            other => panic!("an arrived train needs no ETA: {other:?}"),
        }

        // No clock: the read-model never reaches for wall time.
        match train_eta(&pre_merge_steps("2026-09-04T11:55:00Z"), &basis, None) {
            TrainEta::Unknown { reason } => assert!(reason.contains("clock"), "{reason}"),
            other => panic!("no clock means no estimate: {other:?}"),
        }

        // Boarded, but the collect step carries no stamp: elapsed is
        // unreadable, so there is nothing to subtract.
        let unstamped = vec![
            step(
                "collect",
                "Collect what is ready to board",
                StepStatus::Completed,
                json!({}),
            ),
            step(
                "pr",
                "Open the batched PR",
                StepStatus::Completed,
                json!({}),
            ),
        ];
        match train_eta(&unstamped, &basis, fixed_now()) {
            TrainEta::Unknown { reason } => assert!(reason.contains("stamp"), "{reason}"),
            other => panic!("no boarding stamp means no estimate: {other:?}"),
        }

        // Merged, but the merge step carries no stamp. Falling back to
        // the whole-journey figure here would SILENTLY MIX the legs.
        let merged_unstamped = vec![
            done(
                "collect",
                "Collect what is ready to board",
                "2026-09-04T11:00:00Z",
            ),
            done("pr", "Open the batched PR", "2026-09-04T11:00:00Z"),
            step(
                "merged",
                "Merged into main",
                StepStatus::Completed,
                json!({}),
            ),
            step(
                "deployed",
                "Deployed to the playground",
                StepStatus::Ready,
                json!({}),
            ),
        ];
        match train_eta(&merged_unstamped, &basis, fixed_now()) {
            TrainEta::Unknown { reason } => assert!(reason.contains("stamp"), "{reason}"),
            other => panic!("a merged train with no merge stamp must refuse: {other:?}"),
        }
    }

    /// An arrival with a zero or backwards leg is not a 0-second train:
    /// `merge_to_deploy_s` is 0 on every arrival measured, which is why
    /// nothing here reads it. Non-positive legs are dropped, not averaged.
    #[test]
    fn a_zero_length_leg_is_dropped_not_averaged() {
        let mut pop = population(MIN_ETA_ARRIVALS);
        // A backwards pair: closed BEFORE the merge (a clock skew, or a
        // `closed_at` from a different path).
        let mut broken = arrived(1206, 0);
        broken.metadata = json!({
            "outcome": "arrived",
            "closed_at": "2026-09-04T09:00:00Z",
            "arrival_report": { "timings": {
                "board_to_merge_s": 0,
                "merged_at": "2026-09-04T10:00:00Z",
            }},
        });
        pop.push(broken);
        let EtaBasis::Measured {
            board_to_merge,
            merge_to_arrival,
        } = eta_basis(&pop)
        else {
            panic!("the good arrivals still measure");
        };
        assert_eq!(board_to_merge.n, MIN_ETA_ARRIVALS, "the 0 leg is dropped");
        assert_eq!(
            merge_to_arrival.n, MIN_ETA_ARRIVALS,
            "the backwards leg too"
        );
    }

    /// The wire shape: a tagged union, so the SPA reads one field and
    /// gets either a number or a reason — never a bare null.
    #[test]
    fn the_eta_serializes_as_a_tagged_union() {
        let basis = eta_basis(&population(20));
        let v = serde_json::to_value(train_eta(
            &pre_merge_steps("2026-09-04T11:55:00Z"),
            &basis,
            fixed_now(),
        ))
        .unwrap();
        assert_eq!(v["kind"], "estimate");
        assert_eq!(v["leg"], "boarding → arrival");
        assert!(v["remaining_seconds"].is_i64());
        assert!(v["basis"].is_string(), "the basis is stated, not implied");

        let v = serde_json::to_value(train_eta(
            &pre_merge_steps("2026-09-04T11:55:00Z"),
            &eta_basis(&[]),
            fixed_now(),
        ))
        .unwrap();
        assert_eq!(v["kind"], "unknown");
        assert!(v["reason"].is_string());
    }

    /// The status carries the estimate on the train row — the whole
    /// point: David should not have to ask whether a 20-minute transit
    /// is normal.
    #[test]
    fn the_status_carries_an_eta_on_the_train_in_flight() {
        let job = train(vec![], json!({ "boarded_jobs": ["a", "b"] }));
        let steps = pre_merge_steps("2026-09-04T11:55:00Z");
        let status = build_status(YardInputs {
            open_trains: &[(job, steps)],
            arrived_trains: &population(20),
            now: fixed_now(),
            ..Default::default()
        });
        assert!(
            matches!(status.trains[0].eta, TrainEta::Estimate { .. }),
            "the in-flight train states its ETA: {:?}",
            status.trains[0].eta
        );
    }

    /// Car count is NOT a dimension of the estimate, and this test is the
    /// record of why. MEASURED 2026-09-10 over 143 arrivals: Spearman rho
    /// between car count and board→merge is 0.167, and the bucket medians
    /// are 1,140 / 1,197 / 1,256 / 1,259s for 1 / 2-3 / 4-6 / 7+ cars — a
    /// 10% spread BETWEEN buckets against a 770..4,274s spread INSIDE
    /// one. Splitting 143 samples into an 8-sample bucket to move the
    /// median 4% is strictly worse than measuring the whole population,
    /// so the estimate is blind to car count by design.
    #[test]
    fn the_estimate_does_not_vary_with_car_count() {
        let light: Vec<Job> = population(20)
            .into_iter()
            .map(|j| with_cars(j, 1))
            .collect();
        let heavy: Vec<Job> = population(20)
            .into_iter()
            .map(|j| with_cars(j, 16))
            .collect();
        assert_eq!(
            eta_basis(&light),
            eta_basis(&heavy),
            "same timings, different consists — the basis must not move; \
             see the measurement above for why car count is not a dimension"
        );
    }
}

#[cfg(test)]
pub(crate) mod resident_queue_tests {
    use super::*;
    use serde_json::json;
    fn accepted(branch: &str, at: &str) -> (Job, crate::conditional_metadata::Receipt) {
        accepted_as(
            boss_core::job::JobId::new(),
            branch,
            at,
            "agent-test",
            json!({}),
        )
    }

    /// An accepted request with its own id, submitter and extra source.
    pub(crate) fn accepted_as(
        id: boss_core::job::JobId,
        branch: &str,
        at: &str,
        submitter: &str,
        extra: Value,
    ) -> (Job, crate::conditional_metadata::Receipt) {
        use crate::{
            conditional_metadata::{Command, Expected, Receipt},
            gate_reservation::{LaunchIntent, SUBMISSION, Submission},
        };
        let mut row = Job::new(
            "gate-run",
            boss_core::job::Subject::new("custom", "fixture"),
            "Accepted fixture",
            "agent-test",
            boss_core::job::Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 10, 16).unwrap(),
        );
        row.id = id;
        row.status = JobStatus::Open;
        row.metadata = json!({"branch":branch,"sha":"0123456789abcdef0123456789abcdef01234567","hold":"Original HOLD","park_summary":"Original park intent"});
        for (key, value) in extra.as_object().unwrap() {
            row.metadata[key] = value.clone();
        }
        let command_id = uuid::Uuid::new_v4();
        let source = Submission {
            contract_version: 1,
            command: command_id,
            submitted_by: submitter.into(),
            supervisor: "automation:train-conductor".into(),
            intent: LaunchIntent {
                contract_version: 1,
                packet: row.id.to_string(),
                namespace: "fixture".into(),
                name: "fixture".into(),
                head: row.metadata["sha"].as_str().unwrap().into(),
                mode: "full".into(),
                transition_generation: None,
                file_id: "retained-request".into(),
                sha256: "a".repeat(64),
                size_bytes: 1,
            },
            source: row.metadata.as_object().unwrap().clone(),
        };
        let encoded = serde_json::to_value(source).unwrap();
        let command = Command {
            contract_version: 2,
            idempotency_key: command_id,
            expected: std::collections::BTreeMap::from([(
                SUBMISSION.into(),
                Expected {
                    present: false,
                    value: Value::Null,
                },
            )]),
            patch: serde_json::Map::from_iter([(SUBMISSION.into(), encoded)]),
            immutable_keys: vec![SUBMISSION.into()],
            expected_step: None,
            guarded_keys: vec![],
        };
        row = command.apply(&row).unwrap();
        let receipt = Receipt {
            contract_version: 2,
            job_id: row.id,
            actor: submitter.into(),
            command,
            applied_at: parse_instant(at).unwrap(),
            event_id: uuid::Uuid::new_v4(),
            receipt_event_id: Some(uuid::Uuid::new_v4()),
            job: row.clone(),
        };
        (row, receipt)
    }

    /// A run judged to await nothing is in no lane, whatever its steps
    /// say; and everything that could be in one is kept (backlog
    /// e150d1aa). Asked over both owners of a run's branch word.
    #[test]
    fn a_run_that_awaits_nothing_is_in_no_lane_whatever_its_steps_say() {
        use std::collections::HashSet;
        let (mut resident, _) = accepted("feat/settled", "2026-10-16T10:00:00Z");
        resident.status = JobStatus::Closed;
        let mut legacy = resident.clone();
        legacy.metadata = json!({"branch":"feat/settled","hold":"waits"});
        let settled = ["feat/settled".to_string()];
        let verdict = |v: &str| {
            let mut step = Step::new(resident.id, "task", "Verdict", 0);
            step.status = boss_core::job::StepStatus::Completed;
            step.metadata = json!({"verdict":v});
            step
        };
        let lanes = |runs: &[(Job, Vec<Step>)]| {
            let gates = gates_with_acceptances(runs, 3, None, &[]);
            json!([
                stranded_greens(runs, &settled),
                held_greens(runs, &settled),
                garage(runs, &settled),
                limbo(runs, &settled),
                gates.active,
                gates.queued
            ])
        };
        let set: HashSet<&str> = settled.iter().map(String::as_str).collect();
        let empty = HashSet::new();
        for run in [&resident, &legacy] {
            assert!(awaits_nothing(run, &set, &set));
            for v in [
                "green",
                "failed",
                "lost",
                "unreadable",
                "refused",
                "withdrawn",
            ] {
                assert_eq!(lanes(&[(run.clone(), vec![verdict(v)])]), lanes(&[]), "{v}");
            }
            // Each half of the rule, taken away, keeps the run.
            assert!(!awaits_nothing(run, &empty, &set), "no car carries it");
            assert!(!awaits_nothing(run, &set, &empty), "its car is open");
            let mut open = run.clone();
            open.status = JobStatus::Open;
            assert!(!awaits_nothing(&open, &set, &set), "it still runs");
        }
        // The row's branch word moved off its immutable source's: the
        // source cannot be read, so the run is nobody's unparked green,
        // and the settled word keeps it out of the garage.
        let (mut moved, _) = accepted("feat/unclaimed", "2026-10-16T10:00:00Z");
        moved.status = JobStatus::Closed;
        moved.metadata["branch"] = json!("feat/settled");
        assert!(awaits_nothing(&moved, &set, &set));
        assert_eq!(lanes(&[(moved, vec![verdict("green")])]), lanes(&[]));
        // A source that names a branch no car carries keeps its run.
        let (mut unclaimed, _) = accepted("feat/unclaimed", "2026-10-16T10:00:00Z");
        unclaimed.status = JobStatus::Closed;
        assert!(!awaits_nothing(&unclaimed, &set, &set));
        legacy.metadata = json!({"hold":"waits"});
        assert!(!awaits_nothing(&legacy, &set, &set), "no branch is no word");
    }

    /// What a row by itself settles, the whole rules settle too, bound
    /// source or none: a read narrowed by it cannot lose a run the yard
    /// keeps (backlog aad6c5db). `the_adapters_agree_on_every_list_filter_pg`
    /// holds both adapters to this same rule.
    #[test]
    fn a_run_unawaited_on_its_row_is_one_the_whole_rules_drop() {
        use std::collections::HashSet;
        let names = ["spent", " spent", "spent ", "moved", "live", "nobody", ""];
        let claimed: HashSet<&str> = ["spent", "live"].into();
        let settled: HashSet<&str> = ["spent", " spent", "moved"].into();
        let spent = spent_branches(&claimed, &settled);
        assert_eq!(spent, [" spent", "spent"], "moved: no car carries it");
        let (mut dropped, mut left) = (0, 0);
        for source in names {
            for row_name in names {
                for train in [json!(true), json!(false), json!("true"), json!(null)] {
                    for (closed, bound) in
                        [(true, true), (true, false), (false, true), (false, false)]
                    {
                        let (mut run, _) = accepted_as(
                            boss_core::job::JobId::new(),
                            source,
                            "2026-10-16T10:00:00Z",
                            "agent-test",
                            json!({"train_gate": train}),
                        );
                        run.metadata["branch"] = json!(row_name);
                        if closed {
                            run.status = JobStatus::Closed;
                        }
                        if !bound {
                            run.metadata["_immutable_metadata"] = json!({});
                        }
                        let mut legacy = run.clone();
                        let fields = legacy.metadata.as_object_mut().unwrap();
                        fields.remove("gate_submission");
                        for (run, resident) in [(&run, true), (&legacy, false)] {
                            let whole = stranded::is_train_gate(&run.metadata)
                                || awaits_nothing(run, &claimed, &settled);
                            let on_its_row = unawaited_on_its_row(run, &spent);
                            assert!(whole || !on_its_row, "{:?}", run.metadata);
                            // With no submission the two are one rule.
                            assert!(resident || whole == on_its_row, "{:?}", run.metadata);
                            dropped += usize::from(on_its_row);
                            left += usize::from(whole && !on_its_row);
                        }
                    }
                }
            }
        }
        assert!(
            dropped > 0 && left > 0,
            "{dropped} {left}: both arms were met"
        );
    }

    #[test]
    fn resident_next_owner_is_the_original_receipt_supervisor_or_unknown() {
        let (mut row, receipt) = accepted("owned", "2026-10-16T10:00:00Z");
        let read = gates_with_acceptances(
            &[(row.clone(), vec![])],
            3,
            None,
            std::slice::from_ref(&receipt),
        );
        assert_eq!(
            serde_json::to_value(&read.queued[0]).unwrap()["next_owner"],
            "automation:train-conductor"
        );
        row.metadata["gate_submission"]["supervisor"] = json!("another-actor");
        let unread = gates_with_acceptances(&[(row, vec![])], 3, None, &[receipt]);
        assert!(serde_json::to_value(&unread.queued[0]).unwrap()["next_owner"].is_null());
    }

    #[test]
    fn resident_order_and_age_use_original_server_receipt_and_refuse_read_skew() {
        let (mut first, r1) = accepted("first", "2026-10-16T10:00:00.100Z");
        let (mut second, r2) = accepted("second", "2026-10-16T10:00:00.200Z");
        first.metadata["queued_at"] = json!("2099-01-01T00:00:00Z");
        second.metadata["queued_at"] = json!("2000-01-01T00:00:00Z");
        let rows = vec![(second.clone(), vec![]), (first.clone(), vec![])];
        let now = parse_instant("2026-10-16T10:01:00.100Z");
        let receipts = vec![r2.clone(), r1.clone()];
        let view = gates_with_acceptances(&rows, 3, now, &receipts);
        assert!(view.active.is_empty());
        assert_eq!(
            view.queued
                .iter()
                .map(|q| q.branch.as_str())
                .collect::<Vec<_>>(),
            vec!["first", "second"]
        );
        assert_eq!(view.queued[0].waiting_seconds, Some(60));
        assert_eq!(
            parse_instant(&view.queued[0].queued_at),
            Some(r1.applied_at)
        );
        assert_eq!(view.queued[0].position, 1);
        first.workflow_version += 1;
        let unread =
            gates_with_acceptances(&[(first, vec![]), (second, vec![])], 3, now, &receipts);
        assert_eq!(unread.queued.len(), 2);
        assert!(
            unread
                .queued
                .iter()
                .all(|q| q.position == 0 && q.estimated_wait_seconds.is_none()),
            "an unqualified predecessor makes exact order unknown"
        );
        assert!(
            unread
                .queued
                .iter()
                .any(|q| q.waiting_seconds.is_none() && q.queued_at.is_empty())
        );
    }

    /// Backlog b56bfc29. The yard drew every resident request behind
    /// every legacy place, the same rule the resident supervisor counted
    /// by — so resident dec70bf9, accepted 05:42:37Z on 2026-10-19,
    /// rendered behind a legacy place taken an hour after it. One line
    /// across both owners: a legacy place at its `queued_at`, a resident
    /// one at its original acceptance, oldest first.
    #[test]
    fn the_line_interleaves_both_owners_by_when_each_place_was_taken() {
        let (resident, receipt) = accepted("resident", "2026-10-19T05:42:37Z");
        let legacy = |branch: &str, queued: &str| {
            let (mut row, _) = accepted(branch, "2026-10-19T00:00:00Z");
            row.metadata = json!({"branch": branch, QUEUED_AT: queued});
            (row, vec![])
        };
        let rows = vec![
            legacy("later-legacy", "2026-10-19T06:43:13Z"),
            (resident, vec![]),
            legacy("earlier-legacy", "2026-10-19T05:30:00Z"),
        ];
        let view =
            gates_with_acceptances(&rows, 3, parse_instant("2026-10-19T06:50:00Z"), &[receipt]);
        assert_eq!(
            view.queued
                .iter()
                .map(|q| (q.branch.as_str(), q.position))
                .collect::<Vec<_>>(),
            vec![("earlier-legacy", 1), ("resident", 2), ("later-legacy", 3)]
        );
    }

    /// Backlog 64d960e7: the supervisor now orders its line by urgency, a
    /// release at the dock and an age cap, and writes each waiting
    /// request's place on its packet. The yard draws that order: the
    /// placed residents swap into each other's slots, while a legacy
    /// place and an unplaced resident keep the slot arrival gave them.
    /// Shaped on 2026-11-19: the urgent standby re-gate accepted after a
    /// standard first gate, placed ahead of it.
    #[test]
    fn the_line_draws_the_supervisors_recorded_places() {
        let (mut first_gate, r1) = accepted("first-gate", "2026-11-19T14:24:02Z");
        let (mut urgent, r2) = accepted("urgent-re-gate", "2026-11-19T14:37:31Z");
        let (unplaced, r3) = accepted("unplaced", "2026-11-19T14:40:00Z");
        first_gate.metadata[QUEUE_PLACE] = json!({"position": 2, "reason": "position 2: behind 1 gate ahead in line; a first gate, by age"});
        urgent.metadata[QUEUE_PLACE] = json!({"position": 1,
            "reason": "position 1: next for a free gate; urgent: answers urgent item 47601829"});
        let (mut legacy, _) = accepted("legacy", "2026-11-19T00:00:00Z");
        legacy.metadata = json!({"branch": "legacy", QUEUED_AT: "2026-11-19T14:30:00Z"});
        let rows = vec![
            (unplaced, vec![]),
            (legacy, vec![]),
            (first_gate, vec![]),
            (urgent, vec![]),
        ];
        let view = gates_with_acceptances(
            &rows,
            3,
            parse_instant("2026-11-19T14:52:13Z"),
            &[r1, r2, r3],
        );
        assert_eq!(
            view.queued
                .iter()
                .map(|q| (q.branch.as_str(), q.position))
                .collect::<Vec<_>>(),
            vec![
                ("urgent-re-gate", 1),
                ("legacy", 2),
                ("first-gate", 3),
                ("unplaced", 4)
            ]
        );
    }

    #[test]
    fn unbound_native_copy_cannot_move_a_resident_request_into_a_bay() {
        let (mut row, receipt) = accepted("fixture", "2026-10-16T10:00:00Z");
        row.metadata["gate_launch_intent"] = json!({"sha256":"unbound"});
        row.metadata["gate_launch_observation"] = json!({"uid":"copied-uid","request_sha256":"unbound","created_at":"2026-10-16T10:01:00Z"});
        let view = gates_with_acceptances(
            &[(row, vec![])],
            3,
            parse_instant("2026-10-16T10:02:00Z"),
            &[receipt],
        );
        assert!(
            view.active.is_empty(),
            "a raw copied observation is not the protected native fact"
        );
        assert_eq!(view.queued.len(), 1);
    }

    #[test]
    fn original_park_intent_is_not_reclassified_as_a_deliberate_hold_by_raw_copy_drift() {
        let (mut row, _) = accepted("fixture", "2026-10-16T10:00:00Z");
        row.metadata.as_object_mut().unwrap().remove("park_summary");
        row.metadata["hold"] = json!("Wrong raw HOLD");
        let green = [json!({"verdict":"green"})];
        let view = crate::stranded::unparked_green(&row.metadata, green.iter(), |_| false).unwrap();
        assert!(view.park_intent, "the auto-park original still owes a car");
        assert_eq!(
            view.hold, None,
            "a wrong raw HOLD cannot turn missing promised work into a deliberate brake"
        );
    }

    #[test]
    fn missing_resident_supervision_is_stated_as_unknown() {
        let value = serde_json::to_value(build_status(YardInputs::default())).unwrap();
        assert_eq!(
            value
                .pointer("/gate_queue_supervision/state")
                .and_then(Value::as_str),
            Some("unknown"),
            "missing subsystem evidence must not read as a healthy idle queue"
        );
    }

    #[test]
    fn unqualified_resident_presence_is_visible_unknown_and_never_a_running_bay() {
        let mut row = Job::new(
            "gate-run",
            boss_core::job::Subject::new("custom", "fixture"),
            "Queued fixture",
            "agent-test",
            boss_core::job::Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 10, 16).unwrap(),
        );
        row.status = JobStatus::Open;
        row.metadata = json!({"branch":"fixture","gate_submission":null});
        let view = gates(&[(row, vec![])], 3, Some(chrono::Utc::now()));
        assert!(
            view.active.is_empty(),
            "an unreadable resident envelope is not evidence of native execution"
        );
        assert_eq!(
            view.queued.len(),
            1,
            "the unresolved request must remain visible"
        );
        assert_eq!(
            view.queued[0].position, 0,
            "missing original acceptance cannot invent order"
        );
        assert!(view.queued[0].queued_at.is_empty());
        assert_eq!(view.queued[0].waiting_seconds, None);
        assert_eq!(view.queued[0].estimated_wait_seconds, None);
    }
}
