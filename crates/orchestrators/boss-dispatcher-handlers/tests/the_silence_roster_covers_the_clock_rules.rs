//! The §9a pin on the silence roster's second source.
//!
//! `cadence.silence.sweep` watches two kinds of declared cadence:
//!
//! 1. **Timer-driven kinds**, declared as `interval_minutes.<kind>` args
//!    on the sweep's own rule row. That fact also lives in the systemd
//!    timer that executes the chore, so it is pinned by
//!    `infra/lint/timers-leave-a-packet.sh` — the bash check that fails
//!    CI when a rostered timer's kind is missing from the args, or when
//!    the two numbers disagree.
//! 2. **Clock-rule cadences**, DERIVED from the rule registry by
//!    `cadence_roster::clock_cadences`. Nothing is declared twice here,
//!    so there is nothing to pin in the §9a sense — the rule row is the
//!    single definition. What CAN go wrong is that a new rule drops out
//!    of the derivation silently: a computed `kind`, a guard shape the
//!    parser does not know, a schedule with no minute interval. That is
//!    the same "outside the roster by construction" defect one level up,
//!    and it is what this file refuses.
//!
//! The check lives HERE rather than in the bash lint deliberately. The
//! derivation is Rust; a bash re-implementation of "which rules declare
//! a cadence" would be a second definition of exactly the thing §9a
//! warns about, and it would drift the first time the parser learns a
//! new guard shape. So the preconditions are pinned where the
//! derivation lives, over the SHIPPED registry directory — which is the
//! registry's definition: `boss_dispatcher::rules::seed` publishes it
//! into the `dispatcher_rules` table at boot, and
//! `the_registry_equals_the_authored_directory_after_a_seed` proves the
//! two are the same set.
//!
//! Measured 2026-09-10 (backlog cf0f5e2d): eight clock-rule cadences
//! existed, all eight were outside the roster, and three families of
//! them had been silent for nine to nineteen days with nothing saying
//! so. The public mirror drifted 238 commits behind and a human noticed
//! by hand.

use std::collections::BTreeSet;

use boss_dispatcher::rules::registry::{RawRegistry, authored_why, parse_raw_path};
use boss_dispatcher_handlers::handlers::cadence_roster::{
    ClockCadence, Guard, NotACadence, clock_cadences, unreadable_guard_repair,
};
use boss_dispatcher_handlers::handlers::cadence_silence::declarations;
use boss_testing::dispatcher_rules_dir;

/// The authored registry — the directory, not a file. Adding a rule is
/// dropping a file in. Where it is has ONE definition, shared with the
/// boss-dispatcher tests: `boss_testing::dispatcher_rules_dir` (94f150f9;
/// until 2026-09-14 this file spelled the path itself).
fn shipped_raw() -> RawRegistry {
    parse_raw_path(dispatcher_rules_dir()).expect("parse the shipped rule registry directory")
}

/// The sweep whose roster this is.
const SWEEP_RULE: &str = "cadence-silence-sweep-daily";

#[test]
fn the_silent_factory_rule_explains_the_recovery_window() {
    let explanations = authored_why(&dispatcher_rules_dir()).unwrap();
    let why = &explanations["a-silent-factory-holding-claimed-work-is-alarmed"];
    let normalized = why.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        !normalized.contains("next write on the session withdraws"),
        "a recovered alarm is still open for its relapse window: {why}"
    );
    assert!(
        why.contains("RECOVERED") && why.contains("relapse") && why.contains("expires"),
        "the explanation names recovery, relapse, and expiry: {why}"
    );
}

/// A scheduled rule that spawns no packet, with the reason it is not a
/// declared cadence. Adding a name here is a decision; the default is
/// that a scheduled spawner declares a cadence somebody watches.
///
/// REMOVING a name is equally a decision, and the loop at the bottom of
/// `every_scheduled_rule_declares_a_cadence_or_says_why_not` forces it:
/// an exemption for a rule that is no longer scheduled silently covers
/// the next rule to take that name. `design-review-level-sweep` was
/// dropped on 2026-09-10 for exactly that reason — it ran
/// `docs.design.sweep`, one packet per doc with open questions, and
/// train #298 (`0c86bdfd`) retired the rule along with the whole corpus
/// index it fed (`f5da586c`; no `boss-docs`, no `design-review-spawn`,
/// no `docs/design/*.md` parse). The SHAPE it stood for — a `jobs.spawn`
/// with a computed subject — is still read and still skipped by
/// `clock_cadences`; it just has no shipped rule exhibiting it today, so
/// an entry here would be an exemption with nothing to exempt.
const SPAWNS_NOTHING_ON_PURPOSE: &[(&str, &str)] = &[
    (
        "pending-readiness-every-five-minutes",
        "runs `jobs.reconcile-readiness`, which reevaluates existing packets under their \
         pinned protocols and emits the existing step promotion events. It opens no packet, \
         and a healthy pass may promote ZERO steps. A packet-count silence sweep cannot \
         measure this rule: the work it repairs was opened by other actors and workflows, \
         not by its five-minute clock (backlog 45479130).",
    ),
    (
        "resource-leases-are-swept-every-five-minutes",
        "runs `jobs.sweep-resource-leases`, which POSTs the jobs API's lease sweep door: \
         each lapsed lease becomes one `jobs.step.resource_lease_expired` fact on the packet \
         that claimed it, FLOW released and STOCK left as an obligation (backlog 3aeaf08c). \
         It opens no packet, and on a tick with no lapsed lease it expires NOTHING, which is \
         the healthy reading. The packets it touches are of every kind that bills a pool, so \
         there is no one kind a sweep keyed by kind could watch; a refusal or an undrained \
         backlog is an error on the dispatcher's firing record.",
    ),
    (
        "roster-pools-are-observed-every-five-minutes",
        "runs `pools.observe-rosters`, which POSTs the people service's roster-capacity \
         door: each roster pool whose count changed is published as its next version \
         (backlog a6cb448a). It opens no packet, and on a tick where no roster moved it \
         publishes NOTHING, which is the healthy reading; a refusal or a pool the door could \
         not observe is an error on the dispatcher's firing record.",
    ),
    (
        "network-census-daily",
        "runs `network.census`, which records an observation and spawns no packet. \
         `kind=network-census` has total=0 and always will — a rule that produces no \
         packet cannot be watched by a sweep that reads packets, and reading that zero \
         as 'never fired' is the claim cf0f5e2d's first pass withdrew.",
    ),
    (
        "recheck-failing-probes-hourly",
        "runs `jobs.run-car-probes` scoped to cars whose probe already failed; it files \
         a `run-car-probe` ops-request per such car, so on an hour with no failing probe \
         it produces NOTHING, and that zero is the healthy reading. The packets it does \
         file are the same kind the arrival rule files, so a sweep keyed by kind could \
         not tell the two apart either. Hourly since a9dafed6 (2026-09-19) and still \
         exempt for the same reason: the frequency is not what keeps it out of the \
         roster, spawning no packet is.",
    ),
    (
        "a-station-with-ready-work-and-no-worker-is-alarmed",
        "runs `jobs.station_dead_end_alarm` for an enrolled unstaffed station. A healthy read makes no packet; an alarm is a backlog-item keyed by station and a refused read is recorded on the dispatcher firing.",
    ),
    (
        "a-stalled-gate-feed-is-alarmed",
        "runs `jobs.station_feed_alarm` and files a backlog item only when the gate feed is at or above its published limit with no car departure in the measured window. Other successful firings make no packet.",
    ),
    (
        "board-lock-starvation-is-alarmed",
        "runs `cadence.board_lock_alarm`, which reads the queue-depth boarding cadences' \
         newest firing records and files an urgent backlog-item ONLY when N consecutive \
         boards found the conductor lock held with the dock at threshold (30590b0d). On a \
         tick where boards ran or the dock was below threshold it files NOTHING, which is \
         the healthy reading; its alarms are backlog-items keyed by `board_lock_rule`, not \
         a packet kind a sweep could count, and a refused read is an error on the \
         dispatcher's firing record.",
    ),
    (
        SWEEP_RULE,
        "IS the sweep. Its own firing leaves no packet of a kind — its findings are \
         backlog-items keyed by cadence, and a silence in the sweep itself is the gap \
         backlog 6bf34846 tracks (an alarm that reports through its subject dies with \
         it).",
    ),
    (
        "broker-revokes-the-cloudflare-tunnel-daily",
        "runs `credential.rotate.cloudflare-tunnel` with phase = revoke over rotation \
         packets already parked at `revoke`; it advances those and files nothing, so on \
         a day with no deferred revoke it produces NOTHING, and that zero is the healthy \
         reading (5e8efcf5). The packets it advances are rotate-a-credential, opened by \
         an operator, not by this rule — a sweep keyed by kind would be watching the \
         operator's cadence, not this one's.",
    ),
    (
        "broker-refreshes-the-github-dr-push-token",
        "runs `credential.rotate.github-app-installation` with phase = refresh, which \
         re-mints the one Secret's installation token when its recorded expiry is inside \
         the window and otherwise does nothing (design 76155676, backlog 81eb6d4d). It \
         files no packet: its trace is `credential.installed` on the credential's own \
         registry row (rotated_at), and a refusal — a root not yet placed, a repository \
         the App cannot see — is on the dispatcher's firing record, so a sweep keyed by \
         packet kind has nothing of it to count.",
    ),
    (
        "broker-advances-the-machine-token-rotation",
        "runs `credential.rotate.self-issued` with phase = advance over rotation packets \
         already scoped for boss-machine-token (design 6805c764, car 3); it advances those \
         and files nothing, so on a quarter-hour with no open rotation it produces NOTHING, \
         and that zero is the healthy reading. The packets it advances are \
         rotate-a-credential, opened by an operator, not by this rule — the same reason \
         broker-revokes-the-cloudflare-tunnel-daily stands here.",
    ),
    (
        "broker-advances-the-probe-reader-rotation",
        "runs `credential.rotate.self-issued` with phase = advance over rotation packets \
         already scoped for boss-probe-reader (design b35c22b4, backlog d26515c5); it advances \
         those and files nothing, so on a quarter-hour with no open rotation it produces \
         NOTHING — it reads the packet list and no Secret — and that zero is the healthy \
         reading. The packets it advances are rotate-a-credential, opened by an operator, not \
         by this rule: the reason broker-advances-the-machine-token-rotation stands here.",
    ),
    (
        "sensors-poll-every-5-minutes",
        "runs `sensor.poll`, which reads every declared sensor's SOURCE and opens a packet \
         of the kind the SENSOR ROW declares only when the source recorded something new \
         (design 14c9b2ad, backlog 2d33e111). On a quiet day it produces NOTHING, and that \
         zero is the healthy reading; the kind it opens is tenant data, not a literal in \
         the rule, so a sweep keyed by kind could not name it. A sensor it cannot read is \
         its own loud packet (`sensor_unreadable:<id>`), which is the failure this sweep \
         would otherwise be for.",
    ),
    (
        "a-high-dispatch-refusal-rate-is-alarmed",
        "reads the claims projection and files only above the declared refusal rate. The normal below-bound firing creates no packet. An unread projection fails the firing.",
    ),
    (
        "a-claims-history-retention-that-does-not-drain-is-alarmed",
        "runs `jobs.claims_retention_watch`, which reads the claims projection's retention reading and files one backlog item only when a refusal, or the last drain, is older than the rule's bound (backlog 604eae6d). A pass that drains within the bound creates no packet. An unread reading fails the firing.",
    ),
    (
        "a-growing-queue-with-slowing-merges-is-alarmed",
        "reads complete station flow and train merges. Healthy readings make no packet; an unread source fails the firing.",
    ),
    (
        "ops-runner-queue-watched-every-5-minutes",
        "runs `ops.queue.alarm`, which reads the open ops-request queue and files the \
         `ops_queue:<host>` estate alarm only when a host's oldest waiting request has waited \
         past five runner cadences (backlog a45b38c1). On a healthy day it produces NOTHING, \
         and that zero is the healthy reading; what it would file is an alarm keyed by host, \
         not a packet of a kind a sweep could count. It is itself the watch on a cadence — \
         the runner's — that no packet reports.",
    ),
    (
        "agent-run-dies-when-building-is-silent",
        "runs `jobs.age_out_step`, which completes the `building` step of every open \
         agent-run that has gone silent past the bound (design c87fb59b car 2, backlog \
         39d0b528). It files nothing: it CLOSES packets a dispatch opened, so on an hour \
         with no dead builder it produces NOTHING, and that zero is the healthy reading. \
         The packets it advances are agent-runs opened by `boss dispatch`, an operator's \
         act — a sweep keyed by kind would be watching the operator's cadence, not this \
         one's.",
    ),
    (
        "agent-run-ends-unreported-when-the-handback-never-arrives",
        "runs `jobs.age_out_step`, which completes the `reported` step of every open \
         agent-run whose handback never arrived, so the run reaches its `unreported` \
         terminal and releases the concurrency slot it was holding (backlog 6a5f4214). \
         The same shape as the death rule above: it files nothing and CLOSES packets a \
         dispatch opened, so on an hour with no orphaned handback it produces NOTHING, \
         and that zero is the healthy reading. The packets it advances are agent-runs \
         opened by `boss dispatch`, an operator's act — a sweep keyed by kind would be \
         watching the operator's cadence, not this one's.",
    ),
    (
        "an-abandoned-step-is-reclaimed-when-its-run-died",
        "runs `jobs.reclaim_abandoned_step`, which RELEASES the step a dead agent-run was \
         claimed for — `ready`, unassigned — a bound after the death rule above recorded \
         the death (backlog a3397b01). It files nothing and completes nothing: it puts \
         work back where the claim took it from, so on an hour with no dead run holding a \
         step it produces NOTHING, and that zero is the healthy reading. The packets it \
         touches are of every kind an agent block appears on, so there is no one kind a \
         sweep keyed by kind could watch.",
    ),
    (
        "agent-run-dies-when-its-verdict-never-comes",
        "runs `jobs.age_out_step` on the `verdict` step of an agent-run handed to its gate \
         (backlog 87d1ae40): the same silence bound as the building clock, aimed at a run \
         that gave its robot back at the hand-off. It files nothing: it CLOSES packets a \
         dispatch opened, so on an hour with no stranded verdict it produces NOTHING, and \
         that zero is the healthy reading.",
    ),
    (
        "an-abandoned-step-is-reclaimed-when-its-verdict-died",
        "runs `jobs.reclaim_abandoned_step` for a run whose `verdict` step died (backlog \
         87d1ae40), a bound after the death rule above: it puts the work back where the \
         claim took it from and files nothing, so on an hour with no dead handed run it \
         produces NOTHING, and that zero is the healthy reading.",
    ),
    (
        "agent-run-dies-when-briefed-never-finishes",
        "runs `jobs.age_out_step` on an agent-run left at `briefed` with `building` pending \
         (backlog 130ecb26), ending it on its `died` terminal: the same silence bound as the \
         building clock, aimed at a run whose build never opened. It files nothing: it \
         CLOSES packets a dispatch opened, so on an hour with no half-open run it produces \
         NOTHING, and that zero is the healthy reading.",
    ),
    (
        "an-abandoned-step-is-reclaimed-when-its-unbriefed-run-died",
        "runs `jobs.reclaim_abandoned_step` for a run that died at `briefed` (backlog \
         130ecb26), a bound after the death rule above: it puts the work back where the \
         claim took it from and files nothing, so on an hour with no such dead run it \
         produces NOTHING, and that zero is the healthy reading.",
    ),
    (
        "a-red-gate-returns-the-build-to-its-station",
        "runs `jobs.reclaim_abandoned_step` for a run whose `verdict` a red gate ended \
         `refused` (backlog 2b927025): it puts the item's build back at its station, carrying \
         the gate-run, and files nothing, so on a tick with no red holding a step it produces \
         NOTHING, and that zero is the healthy reading.",
    ),
    (
        "a-refused-run-returns-its-step-to-its-station",
        "runs `jobs.reclaim_abandoned_step` for a run whose `building` ended `refused` \
         (backlog dd49f300): it puts the step back at its station, carrying the run's report, \
         and files nothing, so on a tick with no refused run holding a step it produces \
         NOTHING, and that zero is the healthy reading.",
    ),
    (
        "a-closed-runs-leftover-claims-are-released-every-fifteen-minutes",
        "runs `jobs.reclaim_abandoned_step` in its closed mode (design 834c9d5e D1/D4): it \
         puts a step a closed run still claims back at its station and files nothing, so on a \
         tick where every closed run's claims are already released it produces NOTHING, and \
         that zero is the healthy reading.",
    ),
    (
        "an-urgent-item-is-released-when-unrun-and-rescoped-when-long",
        "runs `jobs.urgent_item_watch`, which releases an urgent item's build claimed with no \
         open agent-run and no car in flight past its bound (backlog 9788e22d), and records a \
         rescope request on an unanswered urgent item that has run for days without converging \
         (design 47c74967 D2). On an hour with neither it produces NOTHING, and that zero is the \
         healthy reading. Its request is metadata on the item and a released step returns to its queue.",
    ),
    (
        "an-urgent-item-owing-only-its-proof-is-lowered",
        "runs `jobs.proof_only_priority`, which lowers an urgent item whose work has landed and \
         gives the priority back when work returns (backlog 0e13e3b4). It opens no packet: it \
         moves one field on an existing item, and an hour with no such item writes NOTHING, \
         which is the healthy reading.",
    ),
    (
        "ready-folds-are-offered-as-one-batch-hourly",
        "runs `jobs.offer_ready_batch`, which nominates up to ten ready design folds to the \
         seat that holds the folding station's work, when five are ready or the oldest has \
         waited seven days (backlog 84d94505). It opens no packet: it writes an assignee on \
         existing steps, and an hour with too few ready or the seat's batch still standing \
         writes NOTHING, which is the healthy reading.",
    ),
    (
        "an-idle-actor-holding-urgent-nominations-is-alarmed",
        "runs `jobs.idle_actor_watch`, which files one urgent backlog-item alarm per agent \
         that holds a ready urgent nomination with no agent-run open and none moved inside \
         its bound (backlog 861360bc), held by the alarm staying open. On a tick with every \
         holder working it produces NOTHING, and that zero is the healthy reading; what it \
         files is an alarm keyed by actor, not a packet of a kind a sweep could count. It is \
         itself the watch on a stopped factory, which no event reports.",
    ),
    (
        "a-silent-factory-holding-claimed-work-is-alarmed",
        "runs `jobs.silent_session_watch`, which files one urgent backlog-item alarm per agent \
         that holds claimed work while its open work-session has had no write of its own for \
         its bound (backlog 628dc540). A new session write records recovery, and the watch \
         holds an eligible alarm open until its relapse window expires. On a tick with every \
         busy factory writing it produces NOTHING, and that zero is the \
         healthy reading; what it files is an alarm keyed by actor, not a packet of a kind a \
         sweep could count. It is itself the watch on a factory stopped at a model limit, \
         which no event reports.",
    ),
    (
        "a-declared-worker-receipt-is-observed-every-five-minutes",
        "runs `jobs.receipt_overdue`, which files one urgent backlog-item alarm only when \
         a newly declared worker receipt is missing past its native dispatch bound, and \
         records recovery when the receipt arrives or the work ends (da708aaf). A tick \
         with no overdue declared receipt produces NOTHING, and that zero is healthy; \
         an existing alarm prevents another filing. Its alarm identity is keyed by rule \
         and run, not a periodic packet kind a silence sweep could count. It watches an \
         absence without killing, reclaiming, or advancing the worker run.",
    ),
    (
        "agent-held-real-work-is-watched-hourly",
        "runs `jobs.agent_step_overdue`, which files one urgent backlog-item alarm per step \
         held by an agent past the duration_hours its pinned workflow version declares, else \
         the rule's stated default (backlogs 078ddcb0, 82007279), and withdraws it once the step no longer waits. On an hour with no late \
         step it produces NOTHING, and that zero is the healthy reading; what it files is an \
         alarm keyed by step, not a packet of a kind a sweep could count. It is itself the \
         watch on work no event reports as late.",
    ),
    (
        "an-unheld-ready-review-past-its-bound-is-alarmed",
        "runs `jobs.unheld_review_watch`, which files one urgent backlog-item alarm per station \
         whose ready reviewer steps nobody holds have waited past the `duration_hours` their \
         pinned workflow declares (backlog f0e604dc), held by the alarm staying open. On an \
         hour with no late unheld review it produces NOTHING, and that zero is the healthy \
         reading; what it files is an alarm keyed by station, not a packet of a kind a sweep \
         could count. It is itself the watch on a claim no event reports as missing.",
    ),
    (
        "an-old-held-review-backlog-is-alarmed",
        "runs `jobs.held_review_age_watch` for the oldest outstanding head-bound pre-board \
         review past the factory's age bound (backlog 3eb9526b). A tick with no such wait \
         produces nothing. The observation files an alarm for the seated coordinator and \
         leaves the review, car and gate alone.",
    ),
    (
        "an-urgent-item-nobody-starts-is-alarmed",
        "runs `jobs.urgent_pin_watch`, which files one urgent backlog-item alarm for its station \
         when urgent steps have stood ready on an agent, or on nobody, past its bound with no \
         run (backlog 3eb1d84d; unowned since backlog 8756ed61). An hour with no such pin produces NOTHING, and that zero is the healthy \
         reading; what it files is an alarm keyed by station, not a packet of a kind a sweep \
         could count. It leaves the pinned steps alone.",
    ),
    (
        "a-factory-idle-past-an-hour-alarms-the-owner",
        "runs `jobs.factory_idle_watch`, which files one urgent backlog-item alarm per idle \
         episode when no car gate has launched for its bound while declared ready work waits, \
         and tells the platform owner by direct message (backlog 5627a4e1). On a tick with a \
         recent car gate it produces NOTHING, and that zero is the healthy reading; what it \
         files is an alarm keyed by episode, not a packet of a kind a sweep could count. It is \
         itself the watch on a stopped factory, which no event reports.",
    ),
    (
        "a-stale-unsigned-publish-is-superseded-daily",
        "runs `jobs.supersede_stale_unsigned`, which files a publish-to-github packet ONLY \
         when an open one is unsigned and its own reading names a newer tree than it \
         measured, and merges the supersession onto the stale one (design 62f27539 C1, \
         backlog 44caee88). On a day with no such packet it files NOTHING, and that zero is \
         the healthy reading. The packets it does file are the kind \
         `publish-to-github-daily` already declares as a cadence on the same mirror, so the \
         sweep already counts them there; a second declaration of that identity would be \
         the same cadence measured twice.",
    ),
    (
        "a-required-observation-opens-when-its-window-ends",
        "runs `jobs.open_due_observations` over the open items that carry a window (design \
         236e5c94, backlog c1203e84). It opens no packet, and a tick with no window ended \
         writes NOTHING, which is the healthy reading; a window that does not read is an \
         error on the dispatcher's firing record.",
    ),
    (
        "a-qualification-ends-when-its-car-leaves-the-set",
        "runs `jobs.end_qualification_with_its_car` over the open car-qualification packets \
         (backlog d5676e2d): one nobody holds, whose car left the set, ends `refused`. It opens \
         no packet, and an hour with none to end writes NOTHING, which is the healthy reading; \
         a car that does not read is an error on the dispatcher's firing record.",
    ),
    (
        "an-earlier-retro-is-superseded-by-the-next-daily",
        "runs `jobs.supersede_by_next`, which merges the supersession keys onto an open retro \
         once a newer one stands on its Subject (design 47c74967 Q4, backlog 21679131). It \
         opens no packet, and a day with no earlier retro open writes NOTHING, which is the \
         healthy reading. The retros themselves are `department-retros-weekly`'s cadence, \
         already on the roster; a refused read or write is an error on the dispatcher's \
         firing record.",
    ),
    (
        "every-control-has-a-real-person-hourly",
        "runs `policy.coverage.alarm`, which reads the policy service's coverage and files one \
         urgent backlog-item alarm per control no real person holds (design 1c4e42e1, backlog \
         47aed706), and withdraws it once the control is held. On an hour with every control \
         held it produces NOTHING, and that zero is the healthy reading; what it files is an \
         alarm keyed by control, not a packet of a kind a sweep could count. It is itself the \
         watch on a state no event reports.",
    ),
    (
        "policy-check-refusals-are-read-hourly",
        "runs `policy.check.refusals.alarm`, which reads the policy check's refusal tally and \
         files one urgent backlog-item alarm when a service's Read on policy-rule has lapsed, \
         and one when the tally overflowed (backlog b8e75382 R3), withdrawing each once a read \
         no longer shows it. On an hour with no lapse it produces NOTHING, and that zero is the \
         healthy reading; what it files is an alarm keyed by finding, not a packet of a kind a \
         sweep could count. It is itself the watch on a warn no event reports.",
    ),
    (
        "an-ask-from-a-stranger-is-read-hourly",
        "runs `machine.gate.asked.alarm`, which reads the machine gate's durable window and \
         files one backlog-item alarm when a value no slot holds was asked about by a caller \
         that is neither the dispatcher nor a depositor the rule names (backlog d653e090). On \
         an hour with no such ask it produces NOTHING, and that zero is the healthy reading; \
         what it files is an alarm keyed by finding, not a packet of a kind a sweep could \
         count. It is itself the watch on a fact no event reports.",
    ),
    (
        "a-flight-past-its-period-is-an-alarm",
        "runs `jobs.flight_overdue`, which files one backlog-item alarm per flight past its \
         observe period with no verdict, or decided and not cleaned up (design c4c2a607, \
         backlog 73c31776), and withdraws it once the flight no longer rots. On an hour with \
         no rotting flight it produces NOTHING, and that zero is the healthy reading; what it \
         files is an alarm keyed by flight, not a packet of a kind a sweep could count. It is \
         itself the watch on a decision no event reports as missing.",
    ),
    (
        "a-standing-hold-its-step-executor-refuses-is-released-hourly",
        "runs `jobs.release_executor_refused` over the open board (backlog 231cb747): every \
         held step whose packet's PINNED executor declaration refuses its holder is released \
         to the step's role audience with an `executor_refused` note. It files nothing and \
         RELEASES steps, so on an hour with no refused holder it produces NOTHING, and that \
         zero is the healthy reading; the steps it moves belong to packets of every kind, so \
         no sweep keyed by kind could count it. Its event twin \
         `a-hold-its-step-executor-refuses-is-released` handles each new assignment.",
    ),
    (
        "a-stranded-review-nomination-returns-to-its-station",
        "runs `jobs.return_stranded_review` over the open cars (backlog eb86a174): a ready \
         review nominated to its car's builder, or unclaimed past the rule's bound, goes back \
         to its station's queue with a `returned_to_station` note. It files nothing and \
         RETURNS steps, so on a tick with no stranded nomination it produces NOTHING, and that \
         zero is the healthy reading; the steps it moves were nominated by hands on cars other \
         doors opened, so no sweep keyed by kind could count it.",
    ),
    (
        "a-changes-held-car-is-returned-and-alarmed-until-repaired",
        "runs `jobs.changes_repair_watch` over the open cars (backlog 205ce78a): a held car \
         standing at a CHANGES verdict has its item's build returned to its station by the \
         verdict rule's own judgement, and files one urgent backlog-item alarm per car past \
         the rule's bound with no repair gate-run since the verdict, held while it stays open. \
         On an hour with no such car it produces NOTHING, and that zero is the healthy \
         reading; what it files is an alarm keyed by car, not a packet of a kind a sweep could \
         count. It is itself the watch on a repair no event reports as missing.",
    ),
    (
        "a-superseded-changes-alarm-is-retired",
        "runs `jobs.changes_alarm_retirement` over alarms opened by the repair watch \
         (backlog 0ad0a353). It records a stale disposition for an existing alarm when \
         its car has a different held head, a later release, or a merged or abandoned \
         terminal. It opens no packet, and a healthy tick can retire zero alarms. \
         Counting backlog items measures filings by the repair watch without measuring \
         whether the retirement rule ran.",
    ),
    (
        "work-session-ends-when-silent",
        "runs `jobs.age_out_step`, which completes the `active` step of every open \
         work-session whose heartbeat is older than the bound (design 511fa7d4 car 2b, \
         backlog da925366). The same shape as the agent-run rule above: it files nothing \
         and CLOSES packets the SessionStart hook opened, so on an hour with no abandoned \
         session it produces NOTHING, and that zero is the healthy reading. The packets it \
         advances are opened by an operator sitting down at a terminal — a sweep keyed by \
         kind would be watching the operator's working hours, not this rule.",
    ),
];

fn shipped() -> (Vec<ClockCadence>, Vec<NotACadence>) {
    let raw = shipped_raw();
    clock_cadences(&raw.rules)
}

/// THE pin: every scheduled rule either declares a cadence the sweep can
/// measure, or is named above with the reason it does not. A rule that
/// falls out of the derivation for any other reason fails here, by name.
#[test]
fn every_scheduled_rule_declares_a_cadence_or_says_why_not() {
    let (cadences, skipped) = shipped();
    assert!(
        !cadences.is_empty(),
        "no clock-rule cadences derived from infra/dispatcher/rules — the scrape broke, so a green \
         result here would mean nothing"
    );
    for s in &skipped {
        let named = SPAWNS_NOTHING_ON_PURPOSE
            .iter()
            .any(|(n, _)| *n == s.rule());
        assert!(
            named,
            "scheduled rule `{}` declares no cadence the silence sweep can measure: {s:?}\n\n  \
             A clock rule that spawns a packet on a schedule IS a declared cadence. Dropping \
             out of the derivation is silent, which is exactly how eight of them went \
             unwatched until 2026-09-10 (cf0f5e2d). Either give the spawn a literal `kind` \
             and `subject` so its identity is fixed, teach \
             `cadence_roster::clock_cadences` the shape, or add the rule to \
             SPAWNS_NOTHING_ON_PURPOSE in this file with the reason no packet is expected.",
            s.rule()
        );
    }
    // A stale exemption is not free: left standing it holds a future rule
    // of that name out of the roster without anyone deciding so.
    let skipped_names: BTreeSet<&str> = skipped.iter().map(NotACadence::rule).collect();
    for (name, _) in SPAWNS_NOTHING_ON_PURPOSE {
        assert!(
            skipped_names.contains(name),
            "SPAWNS_NOTHING_ON_PURPOSE names `{name}`, which now either declares a cadence or \
             is not a scheduled rule any more. Remove the entry — a dead exemption silently \
             covers the next rule to take that name."
        );
    }
}

/// The eight cadences that were dead behind their own guards. Named
/// explicitly: this is the regression the packet was filed for, and a
/// rule deleted or renamed out of the roster should cost a decision, not
/// pass quietly.
#[test]
fn the_measured_clock_cadences_are_on_the_roster() {
    let (cadences, _) = shipped();
    let labels: BTreeSet<String> = cadences.iter().map(ClockCadence::label).collect();
    for want in [
        "maintenance-sweep/image-freshness",
        "maintenance-sweep/disk-headroom",
        "maintenance-sweep/empty-decisions",
        "maintenance-sweep/deploy-convergence",
        // `maintenance-sweep/stale-build-caches` left this list on
        // 2026-09-18: backlog 18df96c4 retired
        // `maintenance-sweep-build-caches-daily`, whose measurement was a
        // disk-report on the forge (blind to a cargo target dir on the dev
        // pod) and whose question the hourly maintenance-dev-scratch-reclaim
        // packet answers on the host where the caches live.
        "maintenance-sweep/cluster-conformance",
        "publish-to-github/github-mirror",
        // Added 2026-09-18 (1dffde5d): the platform retro, weekly, off
        // the `department-retros-weekly` rule's platform half. It was
        // a cadence_rules row before, which NO sweep watched.
        "protocol-retro/infra/protocol-retro",
        // Added 2026-09-27 (backlog 8d77d670, design 97add747): the
        // forge registry's daily prune, the one bound on ~9 GB a day of
        // image growth. A silent day here is the registry growing again
        // unwatched, which is how it reached 92 GB between hand runs.
        "ops-request/forge-registry",
        // Added 2026-09-27 (backlog ede02a78): the weekly documentation
        // flatten. Its guard suppresses a week while a flatten of the
        // decision record is open, and this roster entry is what keeps
        // that hold from retiring the cadence in silence: the sweep
        // names the open packet, and alarms once the hold outlasts its
        // suppression window. doc-flatten had 0 packets ever before an
        // ad hoc run the same day, because nothing opened it.
        "doc-flatten/docs-architecture-decisions",
    ] {
        assert!(
            labels.contains(want),
            "`{want}` is not on the derived roster. These are the clock cadences measured silent \
             on 2026-09-10 — the mirror one for NINETEEN days, the sweeps for nine — and the \
             roster deriving from the rules is what notices next time. This list is \
             deliberately HAND-WRITTEN and not derived: deriving it from the same directory \
             the roster derives from would make this test vacuous, and catching a derivation \
             that silently loses an entry is the whole point. So a shrinking list is an EDIT, \
             and the edit must say why — `maintenance-sweep/doc-status` was removed on \
             2026-09-10 because train #295 (01240ef2) retired \
             `maintenance-sweep-doc-status-daily` with the flush pipeline: that sweep whole \
             content was the stale-statuses drifted-status report, and a packet status IS its \
             status. Found: {labels:?}"
        );
    }
}

/// CONSERVATION, which is stronger than any floor — the shape worth
/// reaching for whenever a derivation PARTITIONS its input.
///
/// `clock_cadences` splits the scheduled rules into exactly two buckets:
/// a measurable cadence, or a named `NotACadence` reason. So their sum
/// must equal the number of scheduled rules in the directory, and that
/// equation survives every legitimate change: teaching the parser a new
/// guard shape moves a rule ACROSS the line and keeps the total, where a
/// floor would have to be re-judged. What it refuses is the one thing a
/// floor cannot see — a rule that lands in NEITHER bucket, which is how
/// eight cadences sat outside the roster for nineteen days (cf0f5e2d).
///
/// Conservation is the strongest of the three non-vacuity shapes and the
/// narrowest: it applies only where the output partitions the input.
/// Where it does, prefer it; `assert_roster_floor!` is for the rest.
#[test]
fn every_scheduled_rule_lands_in_exactly_one_bucket() {
    let raw = shipped_raw();
    let scheduled = raw.rules.iter().filter(|r| r.schedule.is_some()).count();
    let (cadences, skipped) = clock_cadences(&raw.rules);
    assert_eq!(
        cadences.len() + skipped.len(),
        scheduled,
        "{scheduled} rules in infra/dispatcher/rules carry a schedule, but the derivation accounted for \
         {} of them ({} cadences + {} named non-cadences). A scheduled rule in neither bucket \
         is a cadence nobody watches and nobody can name — and unlike a thinned roster, no \
         floor would notice, because the count it left behind is still plausible.",
        cadences.len() + skipped.len(),
        cadences.len(),
        skipped.len()
    );
    // And the partition is not trivially empty on both sides.
    boss_testing::assert_roster_floor!(
        raw.rules,
        40,
        "the authored dispatcher rule registry infra/dispatcher/rules (61 files on 2026-09-11)"
    );
}

/// FAIL-CLOSED on the guard. The sweep explains a silence by naming the
/// open packet its guard asks about; a guard shape the parser cannot read
/// is a suppression nobody can name, so it must be taught rather than
/// discovered during the next nineteen-day outage.
#[test]
fn every_derived_cadence_has_a_readable_guard_or_none_at_all() {
    let (cadences, _) = shipped();
    boss_testing::assert_roster_floor!(
        cadences,
        6,
        "the clock cadences derived from infra/dispatcher/rules (7 on 2026-09-11)"
    );
    for c in &cadences {
        if let Some(Guard::Unreadable(src)) = &c.guard {
            // The message is the roster module's own (fbcac8b4): an
            // author meeting this refusal needs BOTH repairs, and the
            // one this test used to name alone — teach the parser — is
            // the unreachable one when the guard is a condition rather
            // than a dedup question.
            panic!("{}", unreadable_guard_repair(&c.rule, src));
        }
    }
}

/// §9a, the direction that matters here: a clock-rule cadence must NOT
/// also be declared on the sweep's args. Derived and declared would be
/// the same fact in two places — and the declared one is coarser (seven
/// sweep rules share the kind `maintenance-sweep`), so the pair would
/// alarm twice and disagree about what is silent.
#[test]
fn no_clock_rule_kind_is_also_declared_on_the_sweeps_args() {
    let raw = shipped_raw();
    let sweep = raw
        .rules
        .iter()
        .find(|r| r.name == SWEEP_RULE)
        .unwrap_or_else(|| panic!("{SWEEP_RULE} is in the shipped registry"));
    let args: Vec<(String, boss_dispatcher::rules::expr::Value)> = sweep
        .do_steps
        .iter()
        .flat_map(|d| d.args.iter())
        .map(|(k, v)| {
            // The stored arg is an expression source; every roster entry
            // is a quoted integer literal.
            let n: i64 = v.trim().trim_matches('"').parse().unwrap_or(-1);
            (k.clone(), boss_dispatcher::rules::expr::Value::Int(n))
        })
        .collect();
    let declared: BTreeSet<String> = declarations(&args).into_iter().map(|(k, _)| k).collect();
    assert!(
        !declared.is_empty(),
        "read no `interval_minutes.*` declarations off {SWEEP_RULE} — the parse broke, so \
         this check would pass vacuously"
    );

    let (cadences, _) = shipped();
    for c in &cadences {
        assert!(
            !declared.contains(&c.kind),
            "kind `{}` is BOTH declared on {SWEEP_RULE}'s args and derived from clock rule \
             `{}`. One fact, two places (CLAUDE.md §9a) — and they are not even the same \
             fact: the derived roster watches `{}` while the arg watches every packet of \
             `{}` together, so the pair would file two alarms and disagree about which is \
             silent. Drop the arg; the rule row already says it.",
            c.kind,
            c.rule,
            c.label(),
            c.kind
        );
    }
}
