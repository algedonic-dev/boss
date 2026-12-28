//! WHAT OUTRANKS REGULAR ORDER — the top board's first row (backlog
//! 74569e94, design ea906603 Q1, decided 2026-09-27).
//!
//! David, 2026-09-26: show urgent jobs on the top board. The data was
//! on every job row (measured that morning: 17 of 460 open packets were
//! urgent, every one a backlog-item) and no read answered it — `GET
//! /api/jobs` has no priority parameter, and the HUD is one read by
//! design. So it is a field on `GET /api/yard/regions`, computed here
//! once, and `boss orient` prints the same payload.
//!
//! WHICH PRIORITIES OUTRANK is the band's `outranks_standard` flag
//! (backlog 9ca42fe5, design 67f17da0 D2-D3): the priority is a number
//! and its band, a registry row under `infra/platform/priority-bands/`,
//! says whether it is listed here. Today that is Critical, 700 and
//! above, which absorbed `emergency` and `urgent`; `standard` and
//! `scheduled` sit in Standard, so the legacy words answer as they did.
//! The board used to read the station discipline's four-step rank and
//! ask the store for the two words by exact value, so a 750 — Critical
//! by its band — was neither fetched nor kept (review 7014e0c5 of car
//! b1a0a277, note_rank_readers_left). High drains before Standard and
//! is NOT on the board: David gave it no flag (2026-10-31), and the
//! flag, not the drain order, is what the board shows.
//!
//! Pure: the handler reads the open packets in those bands' ranges
//! ([`outranking_ranges`]; real partition only — a simulated emergency
//! is the sim's, not the operator's) with their steps, and the stations
//! they stand at come from the same pass the marshalling region is
//! judged on.

use boss_core::job::{Job, Priority, Step, StepStatus};
use serde::{Deserialize, Serialize};

use crate::regions::StationReading;

/// Whether a packet of this priority is listed above regular order: its
/// band's `outranks_standard` flag, through the one reader. A registry
/// that cannot name the band (a build defect `the_tree_registry_parses`
/// refuses) lists nothing rather than guess a flag, as escalation does;
/// the handler's read refuses first, through [`outranking_ranges`], so
/// the board is then unread rather than empty.
pub fn outranks_regular_order(p: Priority) -> bool {
    boss_core::priority::band_of(p).is_ok_and(|band| band.outranks_standard)
}

/// The priority NUMBERS the board lists — each flagged band's inclusive
/// `(floor, ceiling)`, which the handler narrows its read to, one query
/// each (`JobFilter::priority_range`). Bands are disjoint, so no packet
/// is read twice. `None` when the tree's registry does not validate.
pub fn outranking_ranges() -> Option<Vec<(u16, u16)>> {
    let bands = boss_core::priority::bands().ok()?;
    Some(
        bands
            .all()
            .iter()
            .filter(|band| band.outranks_standard)
            .map(|band| (band.floor, bands.ceiling(band)))
            .collect(),
    )
}

/// Where a packet stands: its first ready-or-active step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct At {
    /// The step's spec slug, where the step has one.
    pub slug: Option<String>,
    pub title: String,
    pub status: StepStatus,
    /// Who holds it, when anyone does.
    pub assignee_id: Option<String>,
    /// WHETHER ANYONE IS ON IT (backlog 8e9d3723): for an ACTIVE step an
    /// agent holds, the open `agent-run` working it — or that none is.
    /// `None` for a ready step (nothing has claimed it) and for a step a
    /// human holds (a human's claim has no run to read).
    #[serde(default)]
    pub run: Option<StepRun>,
    /// WHETHER ANYTHING CAN DISPATCH IT (backlog e2519eca): for a READY
    /// step, [`Dispatch::Undispatchable`] when nothing can hand it to
    /// anyone. `None` for an active step (whose question is its run),
    /// for a step that carries an agent block, for one a person holds,
    /// and for an unclaimed one a person's queue awaits — `human_only`,
    /// or routed to a role or station (backlog d2d59ba2).
    #[serde(default)]
    pub dispatch: Option<Dispatch>,
}

/// A READY STEP NOTHING CAN DISPATCH (backlog e2519eca, proposal (3) of
/// 8e9d3723). Measured 2026-10-09: ff309ce6 stood at `prove-delivery`
/// READY, held by agent-claude, and `boss dispatch` refused it because
/// that step of backlog-item declares no agent block — so no session
/// could hand it to an agent, no person held it, and the board printed
/// it as `at prove-delivery (ready, agent-claude)`, the same words as a
/// step a dispatch would pick up. The same evening f9d0a9f6 stood in
/// that shape and 62b2a81a at user-feedback's `triage`, which declares
/// no block either.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum Dispatch {
    /// The step carries no agent block — neither its own nor its kind's
    /// ACTIVE row's ([`crate::agent_spec::resolved`], which the handler
    /// applies) — so `boss dispatch` refuses it, and no person holds it.
    /// `kind` and `version` name the row the packet runs: the fix is a
    /// block on that step in its kind's row, or a person on the step.
    Undispatchable { kind: String, version: i32 },
    /// It carries no block and is held, but the agents registry was not
    /// read, so whether a person or an agent holds it is not known —
    /// never a guess either way.
    Unread,
}

/// THE RUN ON A CLAIMED STEP (backlog 8e9d3723). Measured 2026-10-09:
/// five urgent items sat at `build` ACTIVE, claimed by agent-claude, for
/// up to two weeks with no run working any of them — each claim had
/// outlived the session that made it — and the board printed them as
/// `at build (active, agent-claude)`, the same words as an item a
/// builder was on that minute, so every drain session read them as in
/// hand. The agent-run packet already says whether a run is alive; this
/// carries that back to the step it claims.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum StepRun {
    /// An open run names this packet and step and its `building` step
    /// has started.
    Building {
        run: String,
        /// How the run's packet was chosen — `next` or `named`, off the
        /// run's [`crate::agent_runs::SELECTED_BY_KEY`] (backlog
        /// c9dd306a) — and absent for a run that records neither.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selected_by: Option<String>,
    },
    /// An open run names it and has HANDED its car to the gate: its
    /// `building` step completed [`crate::gate_handoff::HANDED`] and its
    /// [`crate::gate_handoff::VERDICT_SLUG`] step is still open (backlog
    /// 8edfe21c). The gate owns the verdict and the run holds no robot
    /// slot, so this is not a held build and not stalled: the source step
    /// stays active only until a gate rule completes the run. It read
    /// `building` until then, the word of a run at work, and a seat
    /// reading MY WORK held new builds to reconcile it (codex-factory
    /// turns 623-631, 2026-12-02). The same shape `boss dispatch` refuses
    /// a second run on (`awaiting_verdict` in boss-cli's dispatch.rs).
    AwaitingVerdict {
        run: String,
        /// As on [`StepRun::Building`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selected_by: Option<String>,
    },
    /// An open run names it, its `building` step has not started, and
    /// the run is still inside the bound its protocol declares for the
    /// worker's own start receipt (backlog 57326714): `boss dispatch`
    /// files the run with `building` READY, and only the worker's
    /// `--started`, sent after it reads the whole brief, makes it active.
    /// Not stalled — the protocol has not yet asked for that receipt.
    /// `expect_minutes` is the bound, read off the `building` step.
    Starting {
        run: String,
        age_minutes: i64,
        expect_minutes: i64,
        /// As on [`StepRun::Building`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selected_by: Option<String>,
    },
    /// An open run names it, and its `building` step never started:
    /// dispatched, never launched (agent-run f58a081d, open 37h with
    /// nothing after its brief) — past its declared start bound, or
    /// declaring none. `age_minutes` is the run's own age at the
    /// server's `now`.
    NeverStarted {
        run: String,
        age_minutes: i64,
        /// As on [`StepRun::Building`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selected_by: Option<String>,
    },
    /// No open run names it: the claim outlived whatever made it. A run
    /// is matched on `metadata.packet` and `metadata.step`, which `boss
    /// dispatch` writes; a hand-filed run spelling neither (28ab195a
    /// carries `review.car`) is no run here.
    NoRun,
    /// No open run names it, and the run its `agent_run` edge names
    /// recorded a review of THIS packet whose verdict read the head the
    /// step stands at now (backlog 06a6a11a): the reviewer's work is
    /// done and nothing is owed to it. A `release` can wait on a hold or
    /// boarding, and `changes` waits on repair. Measured 2026-11-09 and again 2026-11-17:
    /// a held car's reviewer recorded its verdict, reported and closed
    /// as its protocol asks, the review step stays ACTIVE for the
    /// conductor to complete at boarding, and the board printed the car
    /// `STALLED: claimed, no open run` — the words of an abandoned claim.
    /// A verdict at another head is no verdict here, and the claim reads
    /// [`StepRun::NoRun`] again. A label only: it releases nothing.
    Delivered {
        run: String,
        /// The verdict as the run recorded it, `release` or `changes`.
        verdict: String,
        /// The head the verdict read, which is the step's head now.
        head: String,
        /// The review step's current hold when the verdict was RELEASE.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hold: Option<String>,
    },
    /// The runs, or which holders are agents, were not read for this
    /// caller, or the run the step's `agent_run` edge names failed its
    /// read ([`NamedRuns::unread`]) — never a guess either way.
    Unread,
}

impl StepRun {
    /// Whether the claim is stalled: held, and nobody working it.
    pub fn stalled(&self) -> bool {
        matches!(self, StepRun::NoRun | StepRun::NeverStarted { .. })
    }
}

/// What the board reads to say whether a claimed step is worked.
#[derive(Debug, Clone, Copy)]
pub struct Runs<'a> {
    /// The `agent-run` packets, each OPEN one with its steps — every
    /// one, never a page of them: a run missing from a cut page would
    /// read as a claim with no run. Closed runs may ride along (the top
    /// board's runs closed within reach): none is the run working a
    /// claim, and each is read for a delivered verdict exactly as the
    /// by-id rows in `named` are, since `named` skips them.
    pub open: &'a [(Job, Vec<Step>)],
    /// The runs a claimed step's `agent_run` edge names that `open` does
    /// not carry, read by id whatever their status ([`named_runs`]), so a
    /// reviewer that recorded its verdict and closed is still read
    /// (backlog 06a6a11a).
    pub named: &'a NamedRuns,
}

/// What the by-id read of the runs claims name answered: the runs it
/// found, and the ids whose read FAILED. The two absences differ in
/// kind (review run 5839100c, CHANGES at 85beb6d2): a run read and not
/// found is a claim that outlived its run, [`StepRun::NoRun`], while a
/// run whose read failed is [`StepRun::Unread`] — never `NoRun`, which
/// the board prints STALLED, the false alarm a delivered current-head
/// review raised before this read existed, back under a storage fault.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NamedRuns {
    /// The runs read, any status.
    pub runs: Vec<Job>,
    /// The ids whose read failed.
    pub unread: Vec<boss_core::job::JobId>,
}

/// Every id an agent acts as: the agents registry's ids and their
/// aliases. A holder outside it is a human, whose claim has no run and
/// who can take a step no agent can be dispatched to. Read apart from
/// the runs (backlog e2519eca): it is a registry, not a page of
/// packets, so a cut or narrowed run read does not unread it.
pub type Agents = std::collections::BTreeSet<String>;

/// One packet that outranks regular order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Outrank {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub priority: Priority,
    /// The admission instant: the `opened_at` column, else the
    /// `opened_at` metadata stamp, else `opened_on` at midnight —
    /// coarser, and still inside the right day.
    pub opened_at: chrono::DateTime<chrono::Utc>,
    /// Whole minutes from `opened_at` to the server's `now`, so every
    /// reader states one age rather than each clock its own.
    pub age_minutes: i64,
    /// Its first ready-or-active step, or `None` when no step is
    /// workable — a packet between steps says so rather than naming a
    /// step it is not at.
    pub at: Option<At>,
    /// The marshalling stations it stands at, by registry name.
    /// `None` when the stations could not be read — never an empty
    /// list, which would say it stands nowhere.
    pub stations: Option<Vec<String>>,
}

/// The board's row: every OPEN packet in `packets` whose priority
/// outranks regular order, oldest first (ties by id, so two reads of
/// one yard answer in one order). A packet of another priority or
/// status is dropped here too, so the answer never rests on the
/// handler's query alone. `runs` is `None` when the runs could not be
/// read whole for this caller, and `agents` when the agents registry
/// could not be read; every active step then says [`StepRun::Unread`],
/// and a held ready step with no block says [`Dispatch::Unread`] when
/// `agents` is the one missing. The steps' agent blocks are read as
/// handed in, so the handler resolves them against each kind's active
/// row first.
pub fn outranks(
    packets: &[(Job, Vec<Step>)],
    stations: Option<&[StationReading]>,
    runs: Option<Runs<'_>>,
    agents: Option<&Agents>,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<Outrank> {
    let mut board: Vec<Outrank> = packets
        .iter()
        .filter(|(job, _)| {
            job.status == boss_core::job::JobStatus::Open && outranks_regular_order(job.priority)
        })
        .map(|(job, steps)| {
            let opened_at = admitted_at(job);
            let id = job.id.to_string();
            Outrank {
                stations: stations.map(|all| {
                    all.iter()
                        .filter(|s| s.members.contains(&id))
                        .map(|s| s.name.clone())
                        .collect()
                }),
                id,
                kind: job.kind.clone(),
                title: job.title.clone(),
                priority: job.priority,
                opened_at,
                age_minutes: (now - opened_at).num_minutes(),
                at: at(steps).map(|(a, step)| At {
                    run: claim_run(&job.id.to_string(), step, runs, agents, now),
                    dispatch: dispatch(job, step, agents),
                    ..a
                }),
            }
        })
        .collect();
    board.sort_by(|a, b| a.opened_at.cmp(&b.opened_at).then_with(|| a.id.cmp(&b.id)));
    board
}

/// The admission instant, from the finest source the row carries.
fn admitted_at(job: &Job) -> chrono::DateTime<chrono::Utc> {
    job.opened_at
        .or_else(|| crate::regions::opened_at(job))
        .unwrap_or_else(|| {
            chrono::DateTime::from_naive_utc_and_offset(
                job.opened_on.and_time(chrono::NaiveTime::MIN),
                chrono::Utc,
            )
        })
}

/// The first ready-or-active step by the protocol's order, and the
/// step it was read from.
fn at(steps: &[Step]) -> Option<(At, &Step)> {
    steps
        .iter()
        .filter(|s| matches!(s.status, StepStatus::Ready | StepStatus::Active))
        .min_by_key(|s| s.sort_order)
        .map(|s| {
            let at = At {
                slug: s.spec_slug.clone(),
                title: s.title.clone(),
                status: s.status,
                assignee_id: s.assignee_id.clone(),
                run: None,
                dispatch: None,
            };
            (at, s)
        })
}

/// Whether anything can dispatch a READY step: an agent block on it
/// says `boss dispatch` can, and a person holding it says a person
/// will. With neither, nothing will — whether nobody holds it or an
/// agent does, since an agent reaches a step without a block only by a
/// session's hand.
///
/// NOBODY HOLDING IT IS NOT NOBODY AWAITING IT (backlog d2d59ba2,
/// landed-review e7b07edf finding 1). An unclaimed step that is
/// `human_only`, or that names a role or a station, is a person's work
/// waiting on that queue — incident.toml's `review` is all three of
/// unclaimed, platform-admin and human-only, and was counted
/// UNDISPATCHABLE and told to add an agent block its own `human_only`
/// forbids. Only a step that names no audience at all is one nothing
/// will reach. Once an AGENT holds a role-routed step without a block,
/// the role has routed it somewhere no dispatch can follow, so that
/// shape still says so.
fn dispatch(job: &Job, step: &Step, agents: Option<&Agents>) -> Option<Dispatch> {
    if step.status != StepStatus::Ready || crate::agent_spec::projected(&step.metadata).is_some() {
        return None;
    }
    let undispatchable = Dispatch::Undispatchable {
        kind: job.kind.clone(),
        version: job.workflow_version,
    };
    match (step.assignee_id.as_deref(), agents) {
        (None, _) if awaits_a_person(&step.metadata) => None,
        (None, _) => Some(undispatchable),
        (Some(_), None) => Some(Dispatch::Unread),
        (Some(who), Some(agents)) if agents.contains(who) => Some(undispatchable),
        // A person holds it.
        (Some(_), Some(_)) => None,
    }
}

/// Whether an unclaimed step's metadata routes it to a person's queue:
/// it is `human_only`, or carries a non-empty `authority_role` or
/// `station` — the keys an audience projects onto the packet
/// ([`crate::audience::selectors_for`]).
fn awaits_a_person(metadata: &serde_json::Value) -> bool {
    let names = |key: &str| {
        metadata
            .get(key)
            .and_then(serde_json::Value::as_str)
            .is_some_and(|v| !v.trim().is_empty())
    };
    crate::human_only::declared(metadata)
        || names(crate::audience::AUTHORITY_ROLE_KEY)
        || names(crate::audience::STATION_KEY)
}

/// The run on a claimed step of `packet`: judged only for an ACTIVE
/// step an agent holds — a ready step has no claim, and a human's has
/// no run.
///
/// THE ONE PREDICATE (backlog e2519eca item 2). The top board's
/// OUTRANKS row reads it, and so does the caller's own queue —
/// `assignments?for=me`, which `boss orient` prints as NEEDS YOU and MY
/// WORK — so a claim reads STALLED in every section or in none. Until
/// then the queue carried no run, and a claim the board called stalled
/// read as in hand one section down.
pub fn claim_run(
    packet: &str,
    step: &Step,
    runs: Option<Runs<'_>>,
    agents: Option<&Agents>,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<StepRun> {
    if step.status != StepStatus::Active {
        return None;
    }
    // WHO HOLDS IT BEFORE WHETHER THE RUNS WERE READ (backlog 1927aca5,
    // landed-review da21596d). A narrowed `for=me` read knows the agents
    // and withholds only the runs; asking for the runs first read a
    // person's own claim as "run unread", though no run is ever on one.
    let Some(agents) = agents else {
        return Some(StepRun::Unread);
    };
    if !step
        .assignee_id
        .as_deref()
        .is_some_and(|who| agents.contains(who))
    {
        return None;
    }
    let Some(runs) = runs else {
        return Some(StepRun::Unread);
    };
    // Every open run naming this packet and step. One building outranks
    // one starting, which outranks one never started; within a reading,
    // newest first, so the run reported is the latest attempt.
    let rank = |r: &StepRun| match r {
        StepRun::Building { .. } | StepRun::AwaitingVerdict { .. } => 0,
        StepRun::Starting { .. } => 1,
        _ => 2,
    };
    let mut on: Vec<(&Job, StepRun)> = runs
        .open
        .iter()
        .filter(|(j, _)| j.status == boss_core::job::JobStatus::Open && run_names(j, packet, step))
        .map(|(j, steps)| (j, reading(j, steps, now)))
        .collect();
    on.sort_by_key(|(j, r)| (rank(r), std::cmp::Reverse(admitted_at(j))));
    // NO OPEN RUN IS NOT WORK OWED (backlog 06a6a11a): a reviewer that
    // recorded its verdict at this head and closed is done.
    Some(match on.into_iter().next() {
        Some((_, r)) => r,
        None => delivered(packet, step, &runs).unwrap_or(StepRun::NoRun),
    })
}

/// Whether a dispatched run names this packet and step. A step with no
/// spec slug cannot be dispatched.
pub(crate) fn run_names(run: &Job, packet: &str, step: &Step) -> bool {
    step.spec_slug.as_deref().is_some_and(|slug| {
        run.metadata["packet"].as_str() == Some(packet)
            && run.metadata["step"].as_str() == Some(slug)
    })
}

/// [`StepRun::Delivered`]: the run the step's `agent_run` edge names,
/// when it recorded a review of `packet` (`car_release::REVIEW_KEY`, the
/// record `boss review` writes) whose verdict read the head the step
/// stands at NOW — `hold_sha`, which the conductor rewrites when it holds
/// a moved head again, else the release record's `sha`. A dispatched run
/// is held to the packet and step it was opened on, as the release door
/// holds it (`car_release::vouches`). Any fact missing is `None`, and the
/// claim reads no run, as it did before this was read — except the run
/// itself when its read FAILED: that is [`StepRun::Unread`], never a
/// guess either way ([`NamedRuns`]).
///
/// THE RUN IS LOOKED UP IN BOTH READS (review run 4286c5d0, CHANGES at
/// 182ebc74, finding 1): the by-id rows and every row `open` carries.
/// The top board's `open` carries the runs closed within reach, and
/// [`named_runs`] skips each id `open` carries, so a reviewer that closed
/// TODAY was in neither place this looked: it read `no-run`, printed
/// STALLED, for the whole reach window, and `delivered` only once it aged
/// out. A run is one row whichever read answered it.
fn delivered(packet: &str, step: &Step, runs: &Runs<'_>) -> Option<StepRun> {
    fn text<'v>(v: &'v serde_json::Value, pointer: &str) -> Option<&'v str> {
        v.pointer(pointer)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
    let edge = text(&step.metadata, &format!("/{AGENT_RUN_KEY}"))?;
    let names = |id: &boss_core::job::JobId| id.to_string().eq_ignore_ascii_case(edge);
    if runs.named.unread.iter().any(names) {
        return Some(StepRun::Unread);
    }
    let run = runs
        .named
        .runs
        .iter()
        .chain(runs.open.iter().map(|(j, _)| j))
        .find(|j| names(&j.id))?;
    if run.kind != crate::agent_budget::RUN_KIND {
        return None;
    }
    if let Some(on) = text(&run.metadata, "/packet")
        && (!on.eq_ignore_ascii_case(packet)
            || text(&run.metadata, "/step") != step.spec_slug.as_deref())
    {
        return None;
    }
    let review = run.metadata.get(crate::car_release::REVIEW_KEY)?;
    if !text(review, "/car")?.eq_ignore_ascii_case(packet) {
        return None;
    }
    let verdict = text(review, "/verdict").filter(|v| crate::car_release::VERDICTS.contains(v))?;
    let head = text(&step.metadata, &format!("/{}", crate::car::HOLD_SHA))
        .or_else(|| text(&step.metadata, &format!("/{}/sha", crate::car::RELEASE)))?;
    (text(review, "/reviewed_sha")? == head).then(|| StepRun::Delivered {
        run: run.id.to_string(),
        verdict: verdict.to_string(),
        head: head.to_string(),
        // The review remains delivered when a later hold stops the car
        // at this head. Report the current hold beside the old verdict.
        hold: if verdict == crate::car_release::RELEASE {
            crate::stranded::marked(&step.metadata, "hold")
        } else {
            None
        },
    })
}

/// The runs the ACTIVE steps in `steps` name on their `agent_run` edge
/// that `open` does not carry: what a reader reads by id beside the open
/// runs and hands to [`claim_run`] as [`Runs::named`] (backlog 06a6a11a).
/// Each once, in a stable order; an edge that is not a uuid names
/// nothing. Bounded by the steps handed in — a page of claims, never the
/// run log.
pub fn named_runs<'a>(
    steps: impl IntoIterator<Item = &'a Step>,
    open: &[(Job, Vec<Step>)],
) -> Vec<boss_core::job::JobId> {
    let carried: std::collections::BTreeSet<String> =
        open.iter().map(|(j, _)| j.id.to_string()).collect();
    steps
        .into_iter()
        .filter(|s| s.status == StepStatus::Active)
        .filter_map(|s| s.metadata.get(AGENT_RUN_KEY)?.as_str())
        .filter_map(|edge| uuid::Uuid::parse_str(edge.trim()).ok())
        .filter(|id| !carried.contains(&id.to_string()))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .map(boss_core::job::JobId::from_uuid)
        .collect()
}

/// The step-metadata key naming the run a step was dispatched to — the
/// edge `boss dispatch` writes (`car_release::dispatched_reviewer` reads
/// the same key on a car's review step).
const AGENT_RUN_KEY: &str = "agent_run";

/// How far one run has got. Building once its `building` step was
/// claimed (active) or has finished. Otherwise it was briefed and not
/// yet launched: STARTING while its age is inside the start bound the
/// step declares, and never started past it or with no bound declared
/// (backlog 57326714). The bound is the one the receipt-overdue rule
/// holds the worker to, so the board turns STALLED when that alarm can
/// first fire, not fifteen minutes before it.
fn reading(run: &Job, steps: &[Step], now: chrono::DateTime<chrono::Utc>) -> StepRun {
    let id = run.id.to_string();
    let selected_by = crate::agent_runs::selection(&run.metadata).map(str::to_string);
    let building = || {
        steps
            .iter()
            .filter(|s| s.spec_slug.as_deref() == Some("building"))
    };
    // Handed to the gate, verdict still open: the gate's, not a build
    // (8edfe21c). A run with no verdict step predates the hand-off and
    // keeps its old reading.
    let handed = building().any(|s| {
        s.status == StepStatus::Completed
            && s.metadata.get("result").and_then(serde_json::Value::as_str)
                == Some(crate::gate_handoff::HANDED)
    });
    let verdict_open = steps.iter().any(|s| {
        s.spec_slug.as_deref() == Some(crate::gate_handoff::VERDICT_SLUG)
            && s.status != StepStatus::Completed
    });
    if handed && verdict_open {
        return StepRun::AwaitingVerdict {
            run: id,
            selected_by,
        };
    }
    if building().any(|s| matches!(s.status, StepStatus::Active | StepStatus::Completed)) {
        return StepRun::Building {
            run: id,
            selected_by,
        };
    }
    let age = now - admitted_at(run);
    match building().find_map(start_bound) {
        Some(expect_minutes)
            if expect_minutes
                .checked_mul(60)
                .is_some_and(|bound| age.num_seconds() <= bound) =>
        {
            StepRun::Starting {
                run: id,
                age_minutes: age.num_minutes(),
                expect_minutes,
                selected_by,
            }
        }
        _ => StepRun::NeverStarted {
            run: id,
            age_minutes: age.num_minutes(),
            selected_by,
        },
    }
}

/// The minutes a run's worker has to send its start receipt, off the
/// `building` step's [`crate::agent_budget::WORKER_START_EXPECTATION`]
/// (`{ schema = 1, minutes = N }`). `None` for a legacy run that
/// declares none, and for a declaration this reader cannot read — which
/// then reads never started, the louder of the two answers.
fn start_bound(building: &Step) -> Option<i64> {
    let bound = building
        .metadata
        .get(crate::agent_budget::WORKER_START_EXPECTATION)?;
    if !matches!(
        bound.get("schema").and_then(serde_json::Value::as_u64),
        Some(1..=3)
    ) {
        return None;
    }
    if bound["schema"] == 2
        && !crate::agent_budget::observer_start_expectation_valid(
            bound,
            building.assignee_id.as_deref().unwrap_or(""),
        )
    {
        return None;
    }
    // A bounded START's expectation (design e72dc7c9) is read only whole.
    if bound["schema"] == crate::execution_inputs::START_SCHEMA
        && !crate::execution_inputs::start_expectation_valid(bound)
    {
        return None;
    }
    bound
        .get("minutes")
        .and_then(serde_json::Value::as_i64)
        .filter(|m| *m > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_core::job::{JobId, JobStatus, StepId, Subject};
    use serde_json::json;

    fn t(s: &str) -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339(s)
            .unwrap()
            .with_timezone(&chrono::Utc)
    }

    const NOW: &str = "2026-09-27T12:00:00Z";

    fn job(title: &str, priority: Priority, opened_at: Option<&str>) -> Job {
        Job {
            id: JobId::new(),
            kind: "backlog-item".into(),
            workflow_version: 1,
            subject: Subject::new("custom", "s"),
            title: title.into(),
            owner_id: "emp-david".into(),
            status: JobStatus::Open,
            priority,
            opened_on: chrono::NaiveDate::from_ymd_opt(2026, 9, 25).unwrap(),
            opened_at: opened_at.map(t),
            due_on: None,
            closed_on: None,
            metadata: json!({}),
            tags: vec![],
            partition: boss_core::partition::Partition::Real,
        }
    }

    fn step(job: &Job, slug: &str, order: i32, status: StepStatus) -> Step {
        let mut s = Step::new(job.id, "task", slug, order);
        s.id = StepId::new();
        s.spec_slug = Some(slug.into());
        s.title = format!("Do {slug}");
        s.status = status;
        s
    }

    /// A priority set by its number, which may fall between the four
    /// legacy consts.
    fn number(n: u16) -> Priority {
        Priority::try_from(n).unwrap()
    }

    /// The legacy words answer as they did before the band decided:
    /// emergency and urgent outrank regular order, standard and
    /// scheduled do not.
    #[test]
    fn emergency_and_urgent_outrank_regular_order_and_scheduled_does_not() {
        assert!(outranks_regular_order(Priority::Emergency));
        assert!(outranks_regular_order(Priority::Urgent));
        assert!(!outranks_regular_order(Priority::Standard));
        assert!(!outranks_regular_order(Priority::Scheduled));
    }

    /// The BAND decides, not the four-step rank (review 7014e0c5 of car
    /// b1a0a277, note_rank_readers_left on backlog 9ca42fe5): 750 is
    /// Critical, whose `outranks_standard` flag is set, and 650 is High,
    /// which carries no flag although it drains before Standard. The
    /// rank counted 750 as standard because it stands below urgent's
    /// 800.
    #[test]
    fn a_critical_number_outranks_regular_order_and_a_high_one_does_not() {
        assert!(outranks_regular_order(number(750)));
        assert!(!outranks_regular_order(number(650)));
    }

    /// The handler narrows its read by these ranges and the board then
    /// keeps what [`outranks_regular_order`] keeps, so the two must name
    /// the same numbers: a number the board would keep and the read
    /// never fetched is a packet missing from the board in silence.
    /// Every number in 0..=MAX is checked.
    #[test]
    fn the_read_ranges_hold_every_number_whose_band_outranks_standard() {
        let ranges = outranking_ranges().expect("the tree's registry validates");
        let read = |n: u16| ranges.iter().any(|&(lo, hi)| (lo..=hi).contains(&n));
        for n in 0..=boss_core::priority::MAX {
            assert_eq!(
                read(n),
                outranks_regular_order(number(n)),
                "{n}: {ranges:?}"
            );
        }
        assert!(read(750), "{ranges:?}");
        assert!(!read(650), "{ranges:?}");
    }

    #[test]
    fn the_board_lists_a_critical_number_and_not_a_high_one() {
        let critical = job(
            "critical by number",
            number(750),
            Some("2026-09-26T09:00:00Z"),
        );
        let high = job("high by number", number(650), Some("2026-09-25T09:00:00Z"));
        let packets = vec![
            (
                critical.clone(),
                vec![step(&critical, "build", 1, StepStatus::Ready)],
            ),
            (
                high.clone(),
                vec![step(&high, "build", 1, StepStatus::Ready)],
            ),
        ];
        let board = outranks(&packets, Some(&[]), None, None, t(NOW));
        let titles: Vec<&str> = board.iter().map(|o| o.title.as_str()).collect();
        assert_eq!(titles, ["critical by number"]);
        assert_eq!(board[0].priority, number(750));
    }

    #[test]
    fn the_board_lists_only_what_outranks_oldest_first_with_where_it_stands() {
        let old = job(
            "the old urgent",
            Priority::Urgent,
            Some("2026-09-25T09:00:00Z"),
        );
        let fire = job(
            "the fire",
            Priority::Emergency,
            Some("2026-09-27T11:00:00Z"),
        );
        let routine = job("routine", Priority::Standard, Some("2026-09-20T09:00:00Z"));
        let later = job("later", Priority::Scheduled, Some("2026-09-20T09:00:00Z"));
        let mut closed = job("done", Priority::Urgent, Some("2026-09-19T09:00:00Z"));
        closed.status = JobStatus::Closed;
        let mut held = step(&old, "build", 2, StepStatus::Active);
        held.assignee_id = Some("agent-claude".into());
        let packets = vec![
            (
                fire.clone(),
                vec![step(&fire, "triage", 1, StepStatus::Ready)],
            ),
            (routine.clone(), vec![]),
            (later.clone(), vec![]),
            (closed.clone(), vec![]),
            (
                old.clone(),
                vec![
                    step(&old, "filed", 0, StepStatus::Completed),
                    held,
                    step(&old, "proven", 3, StepStatus::Pending),
                ],
            ),
        ];
        let stations = vec![StationReading {
            name: "backlog".into(),
            members: vec![old.id.to_string(), routine.id.to_string()],
            ..Default::default()
        }];
        let board = outranks(&packets, Some(&stations), None, None, t(NOW));

        let titles: Vec<&str> = board.iter().map(|o| o.title.as_str()).collect();
        assert_eq!(titles, ["the old urgent", "the fire"], "{board:?}");

        let o = &board[0];
        assert_eq!(o.kind, "backlog-item");
        assert_eq!(o.priority, Priority::Urgent);
        assert_eq!(o.age_minutes, 2 * 24 * 60 + 3 * 60);
        let at = o.at.as_ref().expect("a workable step");
        assert_eq!(at.slug.as_deref(), Some("build"));
        assert_eq!(at.title, "Do build");
        assert_eq!(at.status, StepStatus::Active);
        assert_eq!(at.assignee_id.as_deref(), Some("agent-claude"));
        assert_eq!(o.stations.as_deref(), Some(&["backlog".to_string()][..]));

        assert_eq!(board[1].age_minutes, 60);
        assert_eq!(board[1].stations.as_deref(), Some(&[][..]));
    }

    /// A packet with no workable step says so, and stations nobody
    /// could read are unread — never "stands nowhere".
    #[test]
    fn no_workable_step_is_none_and_unread_stations_are_null() {
        let j = job("waiting", Priority::Urgent, None);
        let board = outranks(
            &[(j.clone(), vec![step(&j, "later", 0, StepStatus::Pending)])],
            None,
            None,
            None,
            t(NOW),
        );
        assert_eq!(board.len(), 1);
        assert_eq!(board[0].at, None);
        assert_eq!(board[0].stations, None);
        // No instant on the row: the admission day at midnight.
        assert_eq!(board[0].opened_at, t("2026-09-25T00:00:00Z"));
        let wire = serde_json::to_value(&board[0]).unwrap();
        assert_eq!(wire["stations"], serde_json::Value::Null);
        assert_eq!(wire["priority"], json!(800));
    }

    /// With nothing outranking, the board is an empty list — the
    /// answer, read — which a reader says in words.
    #[test]
    fn nothing_outranking_is_an_empty_list() {
        let j = job("routine", Priority::Standard, None);
        assert!(outranks(&[(j, vec![])], Some(&[]), None, None, t(NOW)).is_empty());
    }

    /// An open agent-run naming `packet` and `slug`, opened at `opened`,
    /// whose `building` step stands at `building`.
    fn run(packet: &Job, slug: &str, opened: &str, building: StepStatus) -> (Job, Vec<Step>) {
        let mut r = job("builder run", Priority::Standard, Some(opened));
        r.kind = crate::agent_budget::RUN_KIND.into();
        r.metadata = json!({ "packet": packet.id.to_string(), "step": slug });
        let steps = vec![
            step(&r, "briefed", 1, StepStatus::Completed),
            step(&r, "building", 2, building),
            step(&r, "reported", 3, StepStatus::Pending),
        ];
        (r, steps)
    }

    /// An urgent item at `slug`, held by `who`, at `status`.
    fn held(title: &str, slug: &str, status: StepStatus, who: &str) -> (Job, Vec<Step>) {
        let j = job(title, Priority::Urgent, Some("2026-09-25T09:00:00Z"));
        let mut s = step(&j, slug, 1, status);
        s.assignee_id = Some(who.into());
        (j.clone(), vec![s])
    }

    /// THE CLAIM SAYS WHETHER ANYONE IS ON IT (backlog 8e9d3723): the
    /// five urgent items measured 2026-10-09 at `build` ACTIVE, held by
    /// agent-claude with no run, printed exactly like the one a builder
    /// was on. Each shape the item names, one packet each: a run
    /// building it; a run briefed and never launched (f58a081d's shape:
    /// `building` still pending, 37h on); a claim with no run at all; a
    /// claim whose only run is for ANOTHER step of the same packet; a
    /// human's claim, which has no run to read; and a ready step, which
    /// nothing has claimed. An agent's alias counts as the agent.
    #[test]
    fn an_active_step_an_agent_holds_names_its_run_or_says_it_has_none() {
        let building = held("building", "build", StepStatus::Active, "agent-claude");
        let briefed = held("briefed", "build", StepStatus::Active, "agent-claude");
        let gone = held("gone", "build", StepStatus::Active, "claude@algedonic.dev");
        let elsewhere = held("elsewhere", "build", StepStatus::Active, "agent-codex");
        let human = held("human", "build", StepStatus::Active, "emp-david");
        let ready = held("ready", "triage", StepStatus::Ready, "agent-claude");
        let packets = vec![
            building.clone(),
            briefed.clone(),
            gone.clone(),
            elsewhere.clone(),
            human.clone(),
            ready.clone(),
        ];
        let live = run(
            &building.0,
            "build",
            "2026-09-27T11:00:00Z",
            StepStatus::Active,
        );
        // An OLDER run on the same step that never started does not hide
        // the one building it.
        let stale = run(
            &building.0,
            "build",
            "2026-09-26T11:00:00Z",
            StepStatus::Pending,
        );
        let never = run(
            &briefed.0,
            "build",
            "2026-09-25T23:00:00Z",
            StepStatus::Pending,
        );
        let other_step = run(
            &elsewhere.0,
            "triage",
            "2026-09-27T10:00:00Z",
            StepStatus::Active,
        );
        let mut closed = run(&gone.0, "build", "2026-09-26T10:00:00Z", StepStatus::Active);
        closed.0.status = JobStatus::Closed;
        let open = vec![live.clone(), stale, never.clone(), other_step, closed];
        let agents: std::collections::BTreeSet<String> =
            ["agent-claude", "claude@algedonic.dev", "agent-codex"]
                .into_iter()
                .map(String::from)
                .collect();
        let board = outranks(
            &packets,
            Some(&[]),
            Some(Runs {
                open: &open,
                named: &NamedRuns::default(),
            }),
            Some(&agents),
            t(NOW),
        );
        let run_of = |title: &str| {
            board
                .iter()
                .find(|o| o.title == title)
                .and_then(|o| o.at.as_ref())
                .expect("a workable step")
                .run
                .clone()
        };
        assert_eq!(
            run_of("building"),
            Some(StepRun::Building {
                run: live.0.id.to_string(),
                selected_by: None,
            })
        );
        assert_eq!(
            run_of("briefed"),
            Some(StepRun::NeverStarted {
                run: never.0.id.to_string(),
                age_minutes: 37 * 60,
                selected_by: None,
            })
        );
        assert_eq!(run_of("gone"), Some(StepRun::NoRun));
        assert_eq!(run_of("elsewhere"), Some(StepRun::NoRun));
        assert_eq!(run_of("human"), None);
        assert_eq!(run_of("ready"), None);
        assert!(run_of("gone").is_some_and(|r| r.stalled()));
        assert!(run_of("briefed").is_some_and(|r| r.stalled()));
        assert!(!run_of("building").is_some_and(|r| r.stalled()));

        // The wire every reader parses: a tagged state, kebab-case.
        let wire = |title: &str| {
            serde_json::to_value(board.iter().find(|o| o.title == title).unwrap()).unwrap()
        };
        assert_eq!(wire("gone")["at"]["run"], json!({ "state": "no-run" }));
        assert_eq!(
            wire("briefed")["at"]["run"],
            json!({ "state": "never-started", "run": never.0.id.to_string(), "age_minutes": 37 * 60 })
        );
        assert_eq!(wire("human")["at"]["run"], serde_json::Value::Null);
    }

    /// A DELIVERED CURRENT-HEAD REVIEW IS NOT A STALLED CLAIM (backlog
    /// 06a6a11a). Measured 2026-11-17 on car 4bfaa1f9: its review step
    /// ACTIVE on agent-codex, naming run 950a5222, which had recorded
    /// CHANGES at the branch's head, reported and closed — and the board
    /// said `STALLED: claimed, no open run`, the words of an abandoned
    /// claim. The run the step's `agent_run` edge names is read by id
    /// whatever its status, and its verdict counts only at the head the
    /// step stands at now: `hold_sha`, else the release's `sha`. A
    /// verdict at an older head, a closed run that recorded none, a
    /// review of another car, and a named run read and not found all
    /// stay `no-run`, so abandonment still reads STALLED. A named run
    /// whose read FAILED is `unread` (review run 5839100c): not stalled,
    /// and not delivered either, though the run did record a verdict.
    #[test]
    fn a_delivered_current_head_review_is_not_a_stalled_claim() {
        const H1: &str = "1111111111111111111111111111111111111111";
        const H2: &str = "2222222222222222222222222222222222222222";
        let car = |title: &str| held(title, "review", StepStatus::Active, "agent-codex");
        // A reviewer run on `on`'s review step, CLOSED, recording `review`.
        let reviewer = |on: &Job, review: serde_json::Value| {
            let (mut r, _) = run(on, "review", "2026-09-27T09:00:00Z", StepStatus::Completed);
            r.status = JobStatus::Closed;
            if !review.is_null() {
                r.metadata["review"] = review;
            }
            r
        };
        let review = |on: &Job, verdict: &str, sha: &str| {
            let car = on.id.to_string();
            json!({ "car": car, "verdict": verdict, "reviewed_sha": sha })
        };
        let edge = |c: &mut (Job, Vec<Step>), r: &Job, md: serde_json::Value| {
            c.1[0].metadata = md;
            c.1[0].metadata["agent_run"] = json!(r.id.to_string());
        };

        let mut changes = car("changes at the head");
        let r_changes = reviewer(&changes.0, review(&changes.0, "changes", H1));
        edge(
            &mut changes,
            &r_changes,
            json!({ "hold": "area policy", "hold_sha": H1 }),
        );

        let mut released = car("released at the head");
        let r_release = reviewer(&released.0, review(&released.0, "release", H1));
        edge(
            &mut released,
            &r_release,
            json!({ "hold_sha": H1,
                    "release": { "sha": H1, "review": r_release.id.to_string(), "verdict": "release" } }),
        );

        let mut reheld = car("held after release");
        let r_reheld = reviewer(&reheld.0, review(&reheld.0, "release", H1));
        edge(
            &mut reheld,
            &r_reheld,
            json!({ "hold": "boarding refused",
                    "release": { "sha": H1, "review": r_reheld.id.to_string(), "verdict": "release" } }),
        );

        // The conductor re-held it at H2: the verdict at H1 is no verdict.
        let mut moved = car("moved past its verdict");
        let r_moved = reviewer(&moved.0, review(&moved.0, "changes", H1));
        edge(
            &mut moved,
            &r_moved,
            json!({ "hold": "re-review", "hold_sha": H2 }),
        );

        let held_at_h1 = || json!({ "hold": "h", "hold_sha": H1 });
        let mut silent = car("closed with no verdict");
        let r_silent = reviewer(&silent.0, serde_json::Value::Null);
        edge(&mut silent, &r_silent, held_at_h1());

        let mut foreign = car("verdict on another car");
        let r_foreign = reviewer(&foreign.0, review(&changes.0, "changes", H1));
        edge(&mut foreign, &r_foreign, held_at_h1());

        let mut missing = car("named run not found");
        let r_missing = reviewer(&missing.0, review(&missing.0, "changes", H1));
        edge(&mut missing, &r_missing, held_at_h1());

        // Its run recorded CHANGES at the head; its read failed.
        let mut unread = car("named run read failed");
        let r_unread = reviewer(&unread.0, review(&unread.0, "changes", H1));
        edge(&mut unread, &r_unread, held_at_h1());

        // Its reviewer closed within reach, so it rides in `open` and the
        // by-id read skips it (review run 4286c5d0, finding 1).
        let mut carried = car("closed within reach");
        let r_carried = reviewer(&carried.0, review(&carried.0, "changes", H1));
        edge(&mut carried, &r_carried, held_at_h1());
        let open = vec![(r_carried.clone(), vec![])];

        let packets = vec![
            changes.clone(),
            released.clone(),
            reheld,
            moved.clone(),
            silent.clone(),
            foreign.clone(),
            missing.clone(),
            unread.clone(),
            carried.clone(),
        ];
        let named = NamedRuns {
            runs: vec![
                r_changes.clone(),
                r_release.clone(),
                r_reheld.clone(),
                r_moved,
                r_silent,
                r_foreign,
            ],
            unread: vec![r_unread.id],
        };
        let agents: std::collections::BTreeSet<String> =
            std::iter::once("agent-codex".to_string()).collect();
        let board = outranks(
            &packets,
            Some(&[]),
            Some(Runs {
                open: &open,
                named: &named,
            }),
            Some(&agents),
            t(NOW),
        );
        let run_of = |title: &str| {
            board
                .iter()
                .find(|o| o.title == title)
                .and_then(|o| o.at.as_ref())
                .expect("a workable step")
                .run
                .clone()
        };
        let delivered = |r: &Job, verdict: &str| {
            Some(StepRun::Delivered {
                run: r.id.to_string(),
                verdict: verdict.into(),
                head: H1.into(),
                hold: None,
            })
        };
        assert_eq!(
            run_of("changes at the head"),
            delivered(&r_changes, "changes")
        );
        assert_eq!(
            run_of("released at the head"),
            delivered(&r_release, "release")
        );
        assert_eq!(
            serde_json::to_value(run_of("held after release")).expect("serializable run reading"),
            json!({
                "state": "delivered",
                "run": r_reheld.id.to_string(),
                "verdict": "release",
                "head": H1,
                "hold": "boarding refused",
            })
        );
        assert_eq!(
            run_of("closed within reach"),
            delivered(&r_carried, "changes"),
            "a closed run carried in `open` is judged like a by-id one"
        );
        for title in [
            "moved past its verdict",
            "closed with no verdict",
            "verdict on another car",
            "named run not found",
        ] {
            assert_eq!(run_of(title), Some(StepRun::NoRun), "{title}");
            assert!(run_of(title).is_some_and(|r| r.stalled()), "{title}");
        }
        assert_eq!(run_of("named run read failed"), Some(StepRun::Unread));
        assert!(!run_of("named run read failed").is_some_and(|r| r.stalled()));
        assert!(!run_of("changes at the head").is_some_and(|r| r.stalled()));
        assert!(!run_of("released at the head").is_some_and(|r| r.stalled()));

        // The wire every reader parses.
        let wire = serde_json::to_value(
            board
                .iter()
                .find(|o| o.title == "changes at the head")
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            wire["at"]["run"],
            json!({ "state": "delivered", "run": r_changes.id.to_string(),
                    "verdict": "changes", "head": H1 })
        );

        // What a reader reads by id: each active step's edge, once, less
        // the runs the open read already carries.
        let open = vec![(r_release.clone(), vec![])];
        let mut ready = changes.1[0].clone();
        ready.status = StepStatus::Ready;
        ready.metadata["agent_run"] = silent.1[0].metadata["agent_run"].clone();
        let mut junk = changes.1[0].clone();
        junk.metadata["agent_run"] = json!("not-a-uuid");
        let steps = [&changes.1[0], &changes.1[0], &released.1[0], &ready, &junk];
        assert_eq!(
            named_runs(steps, &open),
            vec![r_changes.id],
            "a repeat, a carried run, a ready step and a non-uuid name nothing more"
        );
    }

    /// THE RUN READING SAYS HOW ITS PACKET WAS CHOSEN (backlog
    /// c9dd306a): a run `boss dispatch --next` took off a station reads
    /// `next`, one whose caller named the packet reads `named`, in every
    /// state that names a run — and a run filed before the record
    /// existed carries no word on the wire at all, never a guess.
    #[test]
    fn a_run_reading_carries_how_its_packet_was_selected() {
        let bound = json!({ (crate::agent_budget::WORKER_START_EXPECTATION): { "schema": 1, "minutes": 15 } });
        let by_queue = held("by-queue", "build", StepStatus::Active, "agent-claude");
        let by_name = held("by-name", "build", StepStatus::Active, "agent-claude");
        let unrecorded = held("unrecorded", "build", StepStatus::Active, "agent-claude");
        let mut queued = run(
            &by_queue.0,
            "build",
            "2026-09-27T11:00:00Z",
            StepStatus::Active,
        );
        queued.0.metadata[crate::agent_runs::SELECTED_BY_KEY] =
            json!({ "next": { "station": "a.platform-admin.opus-5-5", "position": 1 } });
        let mut named = run(
            &by_name.0,
            "build",
            "2026-09-27T11:55:00Z",
            StepStatus::Ready,
        );
        named.0.metadata[crate::agent_runs::SELECTED_BY_KEY] =
            json!({ "named": by_name.0.id.to_string() });
        for s in named
            .1
            .iter_mut()
            .filter(|s| s.spec_slug.as_deref() == Some("building"))
        {
            s.metadata = bound.clone();
        }
        let old = run(
            &unrecorded.0,
            "build",
            "2026-09-27T11:00:00Z",
            StepStatus::Active,
        );
        let open = vec![queued.clone(), named.clone(), old.clone()];
        let agents: std::collections::BTreeSet<String> =
            std::iter::once("agent-claude".to_string()).collect();
        let board = outranks(
            &[by_queue, by_name, unrecorded],
            Some(&[]),
            Some(Runs {
                open: &open,
                named: &NamedRuns::default(),
            }),
            Some(&agents),
            t(NOW),
        );
        let wire = |title: &str| {
            serde_json::to_value(board.iter().find(|o| o.title == title).unwrap()).unwrap()["at"]
                ["run"]
                .clone()
        };
        assert_eq!(
            wire("by-queue"),
            json!({ "state": "building", "run": queued.0.id.to_string(), "selected_by": "next" })
        );
        assert_eq!(
            wire("by-name"),
            json!({ "state": "starting", "run": named.0.id.to_string(), "age_minutes": 5,
                    "expect_minutes": 15, "selected_by": "named" })
        );
        assert_eq!(
            wire("unrecorded"),
            json!({ "state": "building", "run": old.0.id.to_string() })
        );
    }

    /// A RUN THAT HANDED ITS CAR TO THE GATE IS NOT A HELD BUILD
    /// (backlog 8edfe21c). Measured 2026-12-02: codex-factory turns
    /// 623-631 started nothing while waiting to reconcile gate 954ff98a,
    /// with two builder slots free. The source step stays ACTIVE on the
    /// builder while its gate owns the verdict, and this reading said
    /// `building` of it, the same word as a run at work, so MY WORK and
    /// OUTRANKS showed every such claim as a build in hand. The shape is
    /// the one triage read live on run ad6b84b4 and dispatch refused on
    /// run 6f3f4525: `building` completed `handed`, `verdict` ready. A
    /// run still building, one whose verdict is in, and a legacy run with
    /// no verdict step keep their old reading.
    #[test]
    fn a_run_handed_to_its_gate_reads_awaiting_its_verdict_not_building() {
        let items: Vec<_> = ["handed", "at-work", "judged", "legacy"]
            .into_iter()
            .map(|t| held(t, "build", StepStatus::Active, "agent-claude"))
            .collect();
        let with = |item: &(Job, Vec<Step>), building: StepStatus, verdict: Option<StepStatus>| {
            let mut r = run(&item.0, "build", "2026-09-27T11:00:00Z", building);
            for s in
                r.1.iter_mut()
                    .filter(|s| s.spec_slug.as_deref() == Some("building"))
            {
                s.metadata = json!({ "result": crate::gate_handoff::HANDED });
            }
            if let Some(status) = verdict {
                let v = step(&r.0, crate::gate_handoff::VERDICT_SLUG, 3, status);
                r.1.push(v);
            }
            r
        };
        let handed = with(&items[0], StepStatus::Completed, Some(StepStatus::Ready));
        let at_work = with(&items[1], StepStatus::Active, Some(StepStatus::Pending));
        let judged = with(
            &items[2],
            StepStatus::Completed,
            Some(StepStatus::Completed),
        );
        let legacy = with(&items[3], StepStatus::Completed, None);
        let open = vec![
            handed.clone(),
            at_work.clone(),
            judged.clone(),
            legacy.clone(),
        ];
        let agents: std::collections::BTreeSet<String> =
            std::iter::once("agent-claude".to_string()).collect();
        let board = outranks(
            &items,
            Some(&[]),
            Some(Runs {
                open: &open,
                named: &NamedRuns::default(),
            }),
            Some(&agents),
            t(NOW),
        );
        let at = |title: &str| {
            board
                .iter()
                .find(|o| o.title == title)
                .and_then(|o| o.at.as_ref())
                .and_then(|a| a.run.clone())
                .expect("a run reading")
        };
        let wire = |title: &str| {
            serde_json::to_value(board.iter().find(|o| o.title == title).unwrap()).unwrap()["at"]
                ["run"]
                .clone()
        };
        assert_eq!(
            wire("handed"),
            json!({ "state": "awaiting-verdict", "run": handed.0.id.to_string() })
        );
        assert!(!at("handed").stalled(), "its gate is working it");
        for (title, r) in [
            ("at-work", &at_work),
            ("judged", &judged),
            ("legacy", &legacy),
        ] {
            assert_eq!(
                wire(title),
                json!({ "state": "building", "run": r.0.id.to_string() }),
                "{title}"
            );
        }
    }

    /// A RUN STILL INSIDE ITS OWN START BOUND IS STARTING, NOT STALLED
    /// (backlog 57326714, review c58e1892 F1). Since agent-run.toml
    /// declared `worker_start_expectation = { minutes = 15 }` on
    /// `building` (train #956), `boss dispatch` files the run with
    /// `building` READY and only the worker's `--started` makes it
    /// active — 32 s after filing on the run the review measured, with a
    /// 180 KB brief to read first. The board read every such run
    /// `never-started` from its first second. Each shape, one packet
    /// each: five minutes into a 15-minute bound; sixteen minutes in,
    /// past it; a legacy run that declares no bound, one minute in; and
    /// an older run past its bound beside a newer one inside it, where
    /// the newer is the one named.
    /// A bounded START's expectation (design e72dc7c9) gives the board its
    /// minutes only when it is whole; a broken one reads never started.
    #[test]
    fn a_bounded_start_expectation_is_read_only_whole() {
        let mut step = Step::new(boss_core::job::JobId::default(), "task", "Building", 0);
        let mut expected = crate::execution_inputs::start_expectation("START", &json!([]), 15);
        step.metadata =
            json!({ (crate::agent_budget::WORKER_START_EXPECTATION): expected.clone() });
        assert_eq!(start_bound(&step), Some(15));
        expected["start_sha256"] = json!("not a digest");
        step.metadata = json!({ (crate::agent_budget::WORKER_START_EXPECTATION): expected });
        assert_eq!(start_bound(&step), None);
    }

    #[test]
    fn a_run_inside_its_declared_start_bound_is_starting_and_past_it_is_stalled() {
        let bound = json!({ (crate::agent_budget::WORKER_START_EXPECTATION): { "schema": 1, "minutes": 15 } });
        let declared = |packet: &Job, opened: &str| {
            let mut r = run(packet, "build", opened, StepStatus::Ready);
            for s in
                r.1.iter_mut()
                    .filter(|s| s.spec_slug.as_deref() == Some("building"))
            {
                s.metadata = bound.clone();
            }
            r
        };
        let fresh = held("fresh", "build", StepStatus::Active, "agent-claude");
        let late = held("late", "build", StepStatus::Active, "agent-claude");
        let legacy = held("legacy", "build", StepStatus::Active, "agent-claude");
        let retried = held("retried", "build", StepStatus::Active, "agent-claude");
        let five = declared(&fresh.0, "2026-09-27T11:55:00Z");
        let sixteen = declared(&late.0, "2026-09-27T11:44:00Z");
        let old_style = run(
            &legacy.0,
            "build",
            "2026-09-27T11:59:00Z",
            StepStatus::Ready,
        );
        let gave_up = declared(&retried.0, "2026-09-27T10:00:00Z");
        let again = declared(&retried.0, "2026-09-27T11:58:00Z");
        let open = vec![
            five.clone(),
            sixteen.clone(),
            old_style.clone(),
            gave_up,
            again.clone(),
        ];
        let agents: std::collections::BTreeSet<String> =
            std::iter::once("agent-claude".to_string()).collect();
        let board = outranks(
            &[fresh, late, legacy, retried],
            Some(&[]),
            Some(Runs {
                open: &open,
                named: &NamedRuns::default(),
            }),
            Some(&agents),
            t(NOW),
        );
        let run_of = |title: &str| {
            board
                .iter()
                .find(|o| o.title == title)
                .and_then(|o| o.at.as_ref())
                .and_then(|a| a.run.clone())
                .expect("a judged run")
        };
        assert_eq!(
            run_of("fresh"),
            StepRun::Starting {
                run: five.0.id.to_string(),
                age_minutes: 5,
                expect_minutes: 15,
                selected_by: None,
            }
        );
        assert!(!run_of("fresh").stalled());
        assert_eq!(
            run_of("late"),
            StepRun::NeverStarted {
                run: sixteen.0.id.to_string(),
                age_minutes: 16,
                selected_by: None,
            }
        );
        assert!(run_of("late").stalled());
        assert_eq!(
            run_of("legacy"),
            StepRun::NeverStarted {
                run: old_style.0.id.to_string(),
                age_minutes: 1,
                selected_by: None,
            }
        );
        assert_eq!(
            run_of("retried"),
            StepRun::Starting {
                run: again.0.id.to_string(),
                age_minutes: 2,
                expect_minutes: 15,
                selected_by: None,
            }
        );
        let wire = serde_json::to_value(run_of("fresh")).unwrap();
        assert_eq!(
            wire,
            json!({ "state": "starting", "run": five.0.id.to_string(), "age_minutes": 5, "expect_minutes": 15 })
        );
    }

    /// Runs nobody could read are unread on every active step — never
    /// "no run", which is a claim.
    #[test]
    fn unread_runs_are_unread_on_an_active_step_and_absent_on_a_ready_one() {
        let active = held("active", "build", StepStatus::Active, "agent-claude");
        let ready = held("ready", "triage", StepStatus::Ready, "agent-claude");
        let board = outranks(&[active, ready], Some(&[]), None, None, t(NOW));
        let run_of = |title: &str| {
            board
                .iter()
                .find(|o| o.title == title)
                .and_then(|o| o.at.as_ref())
                .and_then(|a| a.run.clone())
        };
        assert_eq!(run_of("active"), Some(StepRun::Unread));
        assert_eq!(run_of("ready"), None);
    }

    /// A PERSON'S CLAIM HAS NO RUN, READ OR NOT (backlog 1927aca5,
    /// landed-review da21596d of car 181a77e3). Under
    /// `assignments?for=me` for a narrowed caller the agents registry IS
    /// read and only the runs are withheld, and the predicate answered
    /// Unread before it asked who held the step — so a `self`-scoped
    /// person's own active claim read "run unread" in NEEDS YOU and MY
    /// WORK, a claim no run can ever be on. With the agents known, a
    /// person's claim is no reading at all; an agent's is still unread
    /// without the runs, and with no registry every holder still is.
    #[test]
    fn a_persons_claim_reads_no_run_even_when_the_runs_were_not_read() {
        let agents: Agents = std::iter::once("agent-claude".to_string()).collect();
        let (person, mine) = held("person", "build", StepStatus::Active, "emp-david");
        let (agent, theirs) = held("agent", "build", StepStatus::Active, "agent-claude");
        let read = |job: &Job, step: &Step, agents: Option<&Agents>| {
            claim_run(&job.id.to_string(), step, None, agents, t(NOW))
        };
        assert_eq!(read(&person, &mine[0], Some(&agents)), None);
        assert_eq!(
            read(&agent, &theirs[0], Some(&agents)),
            Some(StepRun::Unread)
        );
        assert_eq!(read(&person, &mine[0], None), Some(StepRun::Unread));
    }

    /// A READY STEP NOTHING CAN DISPATCH SAYS SO (backlog e2519eca,
    /// proposal (3) of 8e9d3723). ff309ce6's shape, read off the packet:
    /// backlog-item's `prove-delivery` READY, held by agent-claude, with
    /// no agent block — `boss dispatch` refuses it and no person holds
    /// it. One packet per shape: that one; the same step held by nobody;
    /// held by a person, who will take it; a ready step that carries a
    /// block, which a dispatch picks up; and an ACTIVE step with no
    /// block, whose question is its run, not its dispatch.
    #[test]
    fn a_ready_step_with_no_agent_block_and_no_person_on_it_is_undispatchable() {
        let agent_held = held("agent", "prove-delivery", StepStatus::Ready, "agent-claude");
        let mut nobody = held("nobody", "prove-delivery", StepStatus::Ready, "x");
        nobody.1[0].assignee_id = None;
        let person = held("person", "prove-delivery", StepStatus::Ready, "emp-david");
        let mut funded = held("funded", "build", StepStatus::Ready, "agent-claude");
        funded.1[0].metadata = json!({
            "agent_profile": "builder", "agent_model": "opus-5[1m]",
            "agent_budget_usd": 5.0, "agent_effort": "high",
        });
        let active = held("active", "build", StepStatus::Active, "agent-claude");
        let packets = vec![agent_held, nobody, person, funded, active];
        let agents: Agents = ["agent-claude".to_string()].into_iter().collect();

        let dispatch_of = |board: &[Outrank], title: &str| {
            board
                .iter()
                .find(|o| o.title == title)
                .and_then(|o| o.at.as_ref())
                .expect("a workable step")
                .dispatch
                .clone()
        };
        let row = Some(Dispatch::Undispatchable {
            kind: "backlog-item".into(),
            version: 1,
        });
        let board = outranks(&packets, Some(&[]), None, Some(&agents), t(NOW));
        assert_eq!(dispatch_of(&board, "agent"), row);
        assert_eq!(dispatch_of(&board, "nobody"), row);
        assert_eq!(dispatch_of(&board, "person"), None);
        assert_eq!(dispatch_of(&board, "funded"), None);
        assert_eq!(dispatch_of(&board, "active"), None);

        // The wire every reader parses, naming the row to fix.
        let wire =
            serde_json::to_value(board.iter().find(|o| o.title == "agent").unwrap()).unwrap();
        assert_eq!(
            wire["at"]["dispatch"],
            json!({ "state": "undispatchable", "kind": "backlog-item", "version": 1 })
        );

        // With no agents registry, a holder is neither person nor agent:
        // unread, never a guess. Nobody holding it needs no registry.
        let unread = outranks(&packets, Some(&[]), None, None, t(NOW));
        assert_eq!(dispatch_of(&unread, "agent"), Some(Dispatch::Unread));
        assert_eq!(dispatch_of(&unread, "person"), Some(Dispatch::Unread));
        assert_eq!(dispatch_of(&unread, "nobody"), row);
        assert_eq!(dispatch_of(&unread, "funded"), None);
    }

    /// AN UNCLAIMED STEP A PERSON OR A ROLE AWAITS IS NOT UNDISPATCHABLE
    /// (backlog d2d59ba2, landed-review e7b07edf finding 1). Read off
    /// incident.toml's `review`: no holder, `authority_role =
    /// "platform-admin"` and `human_only = true` — the board counted it
    /// UNDISPATCHABLE and told it to add an agent block, which its own
    /// `human_only` forbids (the publish lint refuses that block). One
    /// packet per shape the item names: human-only, role-routed,
    /// station-routed; and two controls — a step that names no audience
    /// at all (still undispatchable), and a role-routed step an AGENT
    /// holds with no block (still undispatchable: the role routed it to
    /// someone who cannot be dispatched onto it).
    #[test]
    fn an_unclaimed_step_a_person_or_a_role_awaits_is_not_undispatchable() {
        let unclaimed = |title: &str, metadata: serde_json::Value| {
            let mut p = held(title, "review", StepStatus::Ready, "x");
            p.1[0].assignee_id = None;
            p.1[0].metadata = metadata;
            p
        };
        let incident = unclaimed(
            "incident",
            json!({ "authority_role": "platform-admin", "human_only": true }),
        );
        let person_only = unclaimed("person-only", json!({ "human_only": "true" }));
        let role = unclaimed("role", json!({ "authority_role": "platform-admin" }));
        let station = unclaimed("station", json!({ "station": "design-review" }));
        let nobody = unclaimed("nobody", json!({}));
        let blank = unclaimed(
            "blank",
            json!({ "authority_role": "", "human_only": false }),
        );
        let mut agent_role = held("agent-role", "review", StepStatus::Ready, "agent-claude");
        agent_role.1[0].metadata = json!({ "authority_role": "platform-admin" });
        let packets = vec![
            incident,
            person_only,
            role,
            station,
            nobody,
            blank,
            agent_role,
        ];
        let agents: Agents = ["agent-claude".to_string()].into_iter().collect();
        let row = Some(Dispatch::Undispatchable {
            kind: "backlog-item".into(),
            version: 1,
        });
        let dispatch_of = |board: &[Outrank], title: &str| {
            board
                .iter()
                .find(|o| o.title == title)
                .and_then(|o| o.at.as_ref())
                .expect("a workable step")
                .dispatch
                .clone()
        };
        for registry in [Some(&agents), None] {
            let board = outranks(&packets, Some(&[]), None, registry, t(NOW));
            assert_eq!(dispatch_of(&board, "incident"), None);
            assert_eq!(dispatch_of(&board, "person-only"), None);
            assert_eq!(dispatch_of(&board, "role"), None);
            assert_eq!(dispatch_of(&board, "station"), None);
            assert_eq!(dispatch_of(&board, "nobody"), row);
            assert_eq!(dispatch_of(&board, "blank"), row);
        }
        let board = outranks(&packets, Some(&[]), None, Some(&agents), t(NOW));
        assert_eq!(dispatch_of(&board, "agent-role"), row);
    }
}
