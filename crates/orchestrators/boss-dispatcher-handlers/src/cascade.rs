//! Static cascade metadata for the dispatcher-rules visualization.
//!
//! The rule registry declares the reactive layer as `trigger event → rule →
//! handler(s)`. To render the full *cascade* — the feedback loops that
//! make the state machine self-drive — the graph also needs two facts
//! that are not in the rule registry:
//!
//!   1. **What each handler causes to be emitted** downstream (by the
//!      API it calls). A loop closes wherever an emitted kind matches
//!      some rule's `on_event` (e.g. `inventory.parts.consume` emits
//!      `inventory.item.consumed`, which re-triggers `spawn-restock`).
//!   2. **The jobs-api / external consequences** that re-enter the rule
//!      set but are NOT dispatcher rules themselves (a new Job's steps
//!      becoming ready; a completed step emitting its `done` topic; an
//!      invoice later being paid by a counterparty). Rendered distinctly
//!      so dispatcher rules stay visually separable from system/external
//!      wiring.
//!
//! Both are authored here — a documented, central "what each side-effect
//! causes" — handed to core's read surface as one
//! [`Cascade`](boss_dispatcher::cascade::Cascade) by the binary that
//! registers these handlers ([`cascade`]), and served by
//! `GET /api/dispatcher/rules`. Kept in sync with the handlers in
//! [`crate::handlers`]; `cascade_handlers_match_rules` (tests) guards
//! against a rule referencing a handler this map forgot, reading the
//! authored registry directory that IS the rule definition.
//!
//! WHY IT LIVES IN THIS CRATE (backlog ec40e269, 2026-09-23). It was
//! `boss_dispatcher::cascade` — a core crate spelling company-module
//! handlers and the AR loop — while the code it describes lived here.
//! Measured on the tree that moved it: 52 handlers, 30 invoked by a
//! product rule under `infra/dispatcher/rules/`, 21 by the example
//! tenants' seeds only (every company-module handler, plus
//! `webhook.notify`), and one, `jobs.complete_step_matching`, by a rule
//! only the operator's own tenant repository declares. The map still
//! lists every handler because this binary still registers every one,
//! and a tenant's rules resolve against exactly this roster (`boss
//! tenant check`); a handler cannot yet be registered by a tenant, which
//! is what keeps the example tenants' handlers in a crate every
//! deployment builds.
//!
//! THIS IS NOT THE RULE REGISTRY'S SECOND COPY, and the question was
//! settled when the registry collapsed to one home (backlog 41ba00cd).
//! The note that used to stand here said the `dispatcher_rules`-registry
//! migration "will fold this into first-class rule/handler metadata". It
//! will not, because the fact is a different one: a rule row says which
//! handler it invokes, and this map says what that HANDLER emits, which
//! is a property of the handler's Rust and of nothing a rule author
//! writes. Moving it onto the rule row would make every rule naming the
//! same handler restate it — CLAUDE.md §9a's duplication, created rather
//! than removed. So it stays one declaration, in the crate whose code it
//! describes, pinned to the rule registry by the guard below.

use boss_dispatcher::cascade::{Cascade, SystemEdge};
use serde::Serialize;
use std::collections::BTreeMap;

/// Event kind(s) each handler causes to be emitted downstream, keyed by
/// the handler's registered name (the `handler = "..."` in a rule file).
/// An empty list is a pure sink (notifier / webhook — emits nothing).
pub fn handler_emits() -> BTreeMap<&'static str, Vec<&'static str>> {
    BTreeMap::from([
        ("inventory.parts.consume", vec!["inventory.item.consumed"]),
        (
            "inventory.overhead.absorb",
            vec!["inventory.overhead.absorbed"],
        ),
        ("commerce.invoice.issue", vec!["commerce.invoice.created"]),
        (
            "products.produce",
            vec!["products.produced", "products.inventory.upserted"],
        ),
        (
            "products.consume",
            vec!["products.consumed", "products.inventory.upserted"],
        ),
        (
            "products.consume_from_invoice",
            vec!["products.consumed", "products.inventory.upserted"],
        ),
        (
            "inventory.po.place",
            vec!["inventory.purchase_order.upserted"],
        ),
        (
            "inventory.receive",
            vec!["inventory.item.received", "inventory.po.status_changed"],
        ),
        (
            "inventory.bill.approve",
            vec!["inventory.vendor_invoice.approved"],
        ),
        ("ledger.bill.approve", vec!["ledger.bill.approved"]),
        (
            "inventory.bill.payment_batch",
            vec!["inventory.vendor_invoice.paid"],
        ),
        ("ledger.bill.payment_batch", vec!["ledger.bill.paid"]),
        ("ledger.tax.accrue", vec!["ledger.tax.accrued"]),
        // One POST, two facts: the settlement endpoint records the
        // charge and release legs in one transaction, each with its
        // own audit event for the rebuild bridge (93f936b9).
        (
            "ledger.keg_deposit.settle",
            vec!["ledger.keg_deposit.charged", "ledger.keg_deposit.released"],
        ),
        // Two emits: the handler POSTs the filing (which records
        // `ledger.tax.filing.created` — the event `tax_filings` is
        // projected from) and then, when `remit=true`, follows with the
        // remit POST.
        (
            "ledger.tax.remit",
            vec!["ledger.tax.filing.created", "ledger.tax.remitted"],
        ),
        ("ledger.payroll.run.submit", vec!["ledger.payroll.run"]),
        ("people.hire", vec!["people.employee.created"]),
        ("people.terminate", vec!["people.employee.updated"]),
        ("shipping.create", vec!["shipping.shipment.created"]),
        ("jobs.spawn", vec!["jobs.job.created"]),
        // The week's retros (1dffde5d): one department-retro per
        // department the classes registry holds, plus the platform's
        // protocol-retro, each a POST /api/jobs — so the only emit is
        // the packet it creates, the same as jobs.spawn. The dedup
        // reads are GETs and a skip is a no-op.
        ("retro.open", vec!["jobs.job.created"]),
        (
            "retro.cancel_absent",
            vec![
                "jobs.job.updated",
                "jobs.step.updated",
                "jobs.step.completed",
                "jobs.job.closed",
            ],
        ),
        // Files one ops-request per probed car aboard an arrived
        // train (28ac45ab); the probe itself runs on the forge and
        // writes back through the jobs API as its own actor, so the
        // only emit this handler owns is the packet it creates.
        ("jobs.run-car-probes", vec!["jobs.job.created"]),
        (
            "jobs.reconcile-readiness",
            vec!["jobs.step.updated", "step.ready.*"],
        ),
        // One fact per lapsed lease, written by the sweep door in the
        // adapter's transaction (backlog 3aeaf08c), or one renewal per
        // agent-run lease its run's progress renews (design 4b7a304d D1);
        // no rule reacts to either.
        (
            "jobs.sweep-resource-leases",
            vec![
                "jobs.step.resource_lease_expired",
                "jobs.step.resource_lease_renewed",
            ],
        ),
        // A changed roster count is the pool's next version, published by
        // the people door through the pool owner (backlog a6cb448a); no
        // rule reacts to it.
        ("pools.observe-rosters", vec!["jobs.pool.published"]),
        // Auto-park (898e41b1): on a gate-run's GREEN gate-verdict step
        // it files the ship-a-change car (`jobs.job.created`), completes
        // that car's three receipt steps (`jobs.step.completed`), and —
        // on the skip/re-gate branches, and when `--park-backlog-item`
        // routes the linked item to `build` — PATCHes metadata
        // (`jobs.job.updated`). Every one is a car or backlog-item write,
        // so the only rule that can re-enter on them is the backlog-item
        // advance rule; nothing it writes is a gate-run, so the park
        // cannot trigger its own trigger.
        (
            "jobs.auto-park",
            vec![
                "jobs.job.created",
                "jobs.step.completed",
                "jobs.job.updated",
            ],
        ),
        ("jobs.complete_step", vec!["jobs.step.completed"]),
        // Ends a car admitted at build whose run or item ended before
        // any gate: the gate-step claim and the evidence are step
        // updates, the `abandoned` marker a job update, and the
        // terminal's completion closes the car. None is an agent-run or
        // backlog-item close, so it cannot re-enter its own rules.
        (
            "jobs.end_unlaunched_car",
            vec![
                "jobs.step.updated",
                "jobs.job.updated",
                "jobs.step.completed",
            ],
        ),
        // Retires a car folded into a carrier whose train arrived
        // (2f75d67d D2): the outcome's evidence, the unfold and the hold
        // lift are step updates, the `landed_twin` marker a job update,
        // and the terminal's completion closes the car. None is a
        // pr-train close, so it cannot re-enter its own rule.
        (
            "jobs.retire_folded_cars",
            vec![
                "jobs.step.updated",
                "jobs.job.updated",
                "jobs.step.completed",
            ],
        ),
        // Clears waiting_on through the job's conditional door — on a
        // close, or on the completion of the step a block named
        // (e6416efa), only on the block as listed (review 9a79128e); the
        // write emits jobs.job.updated (and wakes metadata-gated steps
        // in the same write, aa9980c8). Its receipt marker,
        // jobs.metadata.conditionally_merged, triggers no rule.
        ("jobs.clear_waiting", vec!["jobs.job.updated"]),
        (
            "maintenance.sweep.inspect",
            vec!["jobs.step.completed", "jobs.job.updated"],
        ),
        // An answered sweep measurement judges the sweep that asked
        // for it (970c0c94): a clean `verdict:` line routes the sweep
        // (`jobs.job.updated`, action_needed) and completes its inspect
        // checklist (`jobs.step.completed`); an unclean one merges the
        // reading onto the still-open step (`jobs.step.updated`). Every
        // write is on a maintenance-sweep, never an ops-request, so the
        // close it fires on cannot re-enter it. An unclean reading on a
        // step nobody holds first nominates the reader seat
        // (0f93c8d9), which emits `step.assigned.<kind>` as
        // `jobs.nominate_station_seat`'s nomination does.
        (
            "maintenance.sweep.judge",
            vec![
                "jobs.step.completed",
                "jobs.job.updated",
                "jobs.step.updated",
                "step.assigned.*",
            ],
        ),
        // An answered ops-request's verdict line files the next verb
        // (a1d3c762): a follow-on ops-request (`jobs.job.created`) and
        // a `judged` note on the request it read (`jobs.job.updated`).
        // The follow-on closes `answered` through the same trigger, but
        // a rule never judges the packet it files (same verb, same
        // args), and its answer is a different line, so the chain ends
        // at the follow-on by construction.
        ("ops.judge", vec!["jobs.job.created", "jobs.job.updated"]),
        // A release packet's `tag` step going ready files the
        // tag-release ops-request for the forge (89c95245): one
        // `jobs.job.created`, an ops-request, never a task step, so
        // the shared step.ready.task topic it fires on cannot re-enter
        // it; the request's answer completes the step through
        // complete-release-tag-on-tag-release-answered.
        ("ops.file_tag_release", vec!["jobs.job.created"]),
        // An estate finding files the ops-request of each verb that
        // declares it remedies it (3df309bf), including a declared
        // read-only argument discovery (53c8cb72). The shared admission
        // guards may also PATCH a held request's metadata. Neither fact
        // is an estate comparison, so it cannot re-enter this reactor.
        (
            "ops.file_remedies",
            vec!["jobs.job.created", "jobs.job.updated"],
        ),
        // A completed discovery's conserved stdout may file an explicit
        // passkey remedy request. The same admission guards may annotate
        // an incumbent hold; neither path completes an ops task or grants
        // approval, so the completion reactor does not feed itself.
        (
            "ops.file_discovered_remedies",
            vec!["jobs.job.created", "jobs.job.updated"],
        ),
        // A chore that closed red opens one backlog-item per RED route
        // on its recorded step (ac3270c7): items (`jobs.job.created`)
        // and a `judged` note on the chore it read (`jobs.job.updated`).
        // Every item is a backlog-item, never the chore kind the close
        // fires on, so the chain ends at the operator's queue the way
        // estate.alarm's does.
        (
            "maintenance.chore.file_reds",
            vec!["jobs.job.created", "jobs.job.updated"],
        ),
        (
            "maintenance.chore.file_recorded_field_reds",
            vec!["jobs.job.created", "jobs.job.updated"],
        ),
        // A verdict held on a chore's newest N runs files ONE
        // backlog-item (`jobs.job.created`) and notes what it judged on
        // the firing packet (`jobs.job.updated`), ada4d019. The run that
        // ends the streak closes that item at its triage step, `stale`
        // (`jobs.step.completed`), or notes on it that it recovered
        // (`jobs.job.updated`), 3ff17da3. Every write is to a
        // backlog-item or the chore's own note, never the chore kind's
        // run step, so the chain ends at the operator's queue.
        (
            "maintenance.verdict.streak",
            vec![
                "jobs.job.created",
                "jobs.job.updated",
                "jobs.step.completed",
            ],
        ),
        ("jobs.subjob_resolve", vec!["jobs.step.completed"]),
        // Completes the open branch on the Job a declared edge names
        // (a merged car answering its feedback packet). The completion
        // is what closes the loop: jobs.step.completed → step.done.* →
        // the packet's own `closed` terminal → jobs.job.closed, which
        // re-enters the rule set at notify-filer-on-feedback-terminal.
        // Under `on_failure = "annotate-and-alert"` (f47861a5) a FAILED
        // verb files one urgent backlog-item instead (`jobs.job.created`)
        // and annotates the open step, which is not a completion; the
        // item is the operator's queue, where the chain ends.
        (
            "jobs.complete_linked_step",
            vec!["jobs.step.completed", "jobs.job.created"],
        ),
        // Completes a step on every open packet whose recorded step
        // metadata matches a value the closing Job carries — the
        // converge that records a site's hash making that site's
        // packet `live` (c34583cb). No rule this tree ships names it;
        // the rule is the tenant's.
        ("jobs.complete_step_matching", vec!["jobs.step.completed"]),
        // The cluster-deploy-runner's mid-run `rolled` report completes
        // `converged` on the train whose merge it rolled, once the
        // running jobs API self-reports the same commit (090720c3). The
        // completion opens the train's `arrived` outcome, whose marker
        // rule closes it.
        (
            "jobs.converge_trains_on_rolled",
            vec!["jobs.step.completed"],
        ),
        // A clock rule completes an open step on every packet of a
        // kind that has gone silent past a bound (c87fb59b car 2: an
        // agent-run whose builder died). The completion carries the
        // packet to its own terminal; nothing listens for a run's
        // close, so the loop ends at the packet. A rule naming `post_to`
        // also posts a record as it ends the step (b5a3a174: the
        // `agent_runs` row of a run that never reported), which the
        // agent-runs door records as `agents.run.recorded`; nothing
        // listens for it.
        (
            "jobs.age_out_step",
            vec!["jobs.step.completed", "agents.run.recorded"],
        ),
        // A step going ready is completed from a record its own packet
        // already holds (b951c00a: a builder's pre-green report lands
        // on the green). The completion carries the packet to its own
        // terminal, as the clock's does. A rule naming `post_to` also
        // posts the finish record the packet holds (bb32b2a0: the run's
        // `agent_runs` cost row), which the agent-runs door records as
        // `agents.run.recorded`; nothing listens for it.
        (
            "jobs.complete_step_from_record",
            vec!["jobs.step.completed", "agents.run.recorded"],
        ),
        // A fact that answers a machine-filed item withdraws the open
        // packets carrying its key (ac0a0abd: a redelivered or
        // resolved dead letter closes the item filed for its outbox
        // row): the act merged onto the packet (`jobs.job.updated`),
        // then the step it waits on completed `stale`
        // (`jobs.step.completed`), which carries the item to its own
        // terminal. Nothing listens for that close, so the loop ends
        // at the packet.
        (
            "jobs.retract_matching",
            vec!["jobs.job.updated", "jobs.step.completed"],
        ),
        // The real-work watch (078ddcb0): an hourly clock rule that
        // files (`jobs.job.created`) one backlog-item alarm per step
        // held by an agent past its workflow's declared bound, and
        // withdraws it through the step the alarm waits on
        // (`jobs.step.completed`) or a note (`jobs.job.updated`) once
        // the step no longer waits. Every write is to its OWN alarm; it
        // never touches the late step, so it cannot move what it watches.
        (
            "jobs.agent_step_overdue",
            vec![
                "jobs.job.created",
                "jobs.job.updated",
                "jobs.step.completed",
            ],
        ),
        // The unheld-review watch (f0e604dc): an hourly clock rule that
        // files (`jobs.job.created`) one backlog-item alarm per station
        // whose ready reviews nobody holds have passed their pinned
        // bound, held while it stays open, and sends the platform owner
        // a direct message (35dabc3d), a sink. It writes nothing else,
        // so it cannot move what it watches.
        ("jobs.unheld_review_watch", vec!["jobs.job.created"]),
        // The factory-level pre-board queue age watch files one telemetry
        // item for the seated coordinator (`jobs.job.created`), appends a
        // newer oldest car to it or holds it RECOVERED on a clear reading
        // (`jobs.job.updated`), and withdraws it at its triage once the
        // hold's window passes quiet (`jobs.step.completed`; backlog
        // bffa790a). Every write is to its OWN alarm; it leaves all car
        // steps alone, so it cannot move what it watches.
        (
            "jobs.held_review_age_watch",
            vec![
                "jobs.job.created",
                "jobs.job.updated",
                "jobs.step.completed",
            ],
        ),
        // The urgent-pin watch (3eb1d84d): an hourly clock rule that files
        // (`jobs.job.created`) one telemetry item naming the urgent steps
        // standing unstarted on an agent past its bound, appends a newer
        // one or holds it RECOVERED (`jobs.job.updated`), and withdraws
        // it at its triage (`jobs.step.completed`). Every write is to its
        // OWN alarm, which it never reads as a pin.
        (
            "jobs.urgent_pin_watch",
            vec![
                "jobs.job.created",
                "jobs.job.updated",
                "jobs.step.completed",
            ],
        ),
        // The factory-idle watch (5627a4e1): a fifteen-minute clock rule
        // that files (`jobs.job.created`) one alarm per idle episode and
        // sends the platform owner a direct message, a sink. It writes
        // nothing else, so it cannot move what it watches.
        ("jobs.factory_idle_watch", vec!["jobs.job.created"]),
        // The stale-unsigned supersession (design 62f27539 C1): a daily
        // clock rule that files the successor packet
        // (`jobs.job.created`) and merges `superseded_by` onto the stale
        // one (`jobs.job.updated`), whose own `superseded` terminal then
        // closes it. It completes no step itself.
        (
            "jobs.supersede_stale_unsigned",
            vec!["jobs.job.created", "jobs.job.updated"],
        ),
        // The publish approval's source gate (44db84f6): one filer key on
        // the undecided `approve` step (`jobs.step.updated`). Its rules
        // wake on a main gate's close and on the publish review's end, and
        // it writes neither; over a red the row's own terminal closes the
        // packet.
        ("jobs.refresh_source_gate", vec!["jobs.step.updated"]),
        // The next-of-its-kind supersession (design 47c74967 Q4): a daily
        // clock rule whose only write merges the two supersession keys
        // onto the older packet (`jobs.job.updated`); the row's own
        // `superseded` terminal closes it.
        ("jobs.supersede_by_next", vec!["jobs.job.updated"]),
        // The qualification whose car left the set (d5676e2d): an hourly
        // clock rule whose only write is the packet's own `qualify` step,
        // completed through the conditional door; the row's own `refused`
        // terminal closes it.
        (
            "jobs.end_qualification_with_its_car",
            vec!["jobs.step.updated", "jobs.step.completed"],
        ),
        // The required reading (design 236e5c94, backlog c1203e84): the
        // build's end and a clock rule, whose only write is the item's own
        // window keys through the conditional door (`jobs.job.updated`);
        // the row's `observe` step stands ready on them in the same write.
        ("jobs.open_due_observations", vec!["jobs.job.updated"]),
        // The stale-flight watch (design c4c2a607, 73c31776): an hourly
        // clock rule that files (`jobs.job.created`) one backlog-item
        // alarm per flight past its observe period or decided and not
        // cleaned up, and withdraws it through the step the alarm waits
        // on (`jobs.step.completed`) or a note (`jobs.job.updated`).
        // Every write is to its OWN alarm; it never touches the flight.
        (
            "jobs.flight_overdue",
            vec![
                "jobs.job.created",
                "jobs.job.updated",
                "jobs.step.completed",
            ],
        ),
        // Report-only receipt observation files/retracts its own alarm;
        // no event claims that the watched worker died or delivered.
        (
            "jobs.receipt_overdue",
            vec![
                "jobs.job.created",
                "jobs.job.updated",
                "jobs.step.completed",
            ],
        ),
        // The routing half of the same judgement (a3397b01): a step
        // held by a run that DIED is released — `ready`, unassigned,
        // the dead run's edge cleared. A step UPDATE, never a
        // completion: releasing work is not doing it. Nothing listens
        // on `jobs.step.updated`, and the released step is handed out
        // again by the durable inbox's queue READ, not by an event, so
        // the loop ends at the board.
        ("jobs.reclaim_abandoned_step", vec!["jobs.step.updated"]),
        // A pool that frees re-offers the oldest step waiting in its line
        // (backlog 587f395a): one merge onto that step's `waiting_on`, so
        // `jobs.step.updated` only. The step it writes is READY and holds
        // no allocation, so the merge cannot release one and re-enter the
        // rule; the step is then taken by a claim, an actor's act, so the
        // loop ends at the board.
        ("jobs.reoffer_waiting", vec!["jobs.step.updated"]),
        (
            "jobs.dispatch_refusal_rate",
            vec![
                "jobs.job.created",
                "jobs.job.updated",
                "jobs.step.completed",
            ],
        ),
        // Files, appends to, or withdraws its own retention alarm
        // (backlog 604eae6d), as the refusal-rate watch above does.
        (
            "jobs.claims_retention_watch",
            vec![
                "jobs.job.created",
                "jobs.job.updated",
                "jobs.step.completed",
            ],
        ),
        (
            "jobs.station_queue_growth",
            vec![
                "jobs.job.created",
                "jobs.job.updated",
                "jobs.step.completed",
            ],
        ),
        // An alarm's item nominated to the seat at its owning station
        // (backlog 3eb9526b): the `nomination_requested` record merged
        // onto the step, then an assignee-only PUT — both step updates —
        // and the assignee change is the `step.assigned.<kind>` marker
        // the notifier turns into the seat's message. The rules on that
        // marker notify (a sink) or release a refused hold
        // (`jobs.step.updated` only); none readies a task step, so the
        // nomination cannot re-enter the `step.ready.task` it fires on.
        (
            "jobs.nominate_station_seat",
            vec!["jobs.step.updated", "step.assigned.*"],
        ),
        // A ready at-station step handed to its station (074cb7c8 car
        // 2): the admit door records the frame push
        // (`jobs.job.station_frame_pushed`), one `jobs.step.created` per
        // step of the station's admitted protocol, and the at-station
        // step going active (`jobs.step.updated`); a refusal is only the
        // `admission_refused` note on the step, a `jobs.step.updated`.
        // The step leaves `ready` on admission and a refused step is
        // answered once, so the firing does not re-enter
        // `step.ready.at-station` for the same step.
        (
            "jobs.hand_off_to_station",
            vec![
                "jobs.job.station_frame_pushed",
                "jobs.step.created",
                "jobs.step.updated",
            ],
        ),
        // A held or landed car's reviewer nominated by rule (95f660c1):
        // the same conditional nomination write (`jobs.step.updated`,
        // `step.assigned.*`), or one telemetry alarm per car no row may
        // review (`jobs.job.created`). Its hold twin listens on
        // `jobs.step.updated` of a held `review`, and the write it makes
        // names an assignee, which the handler reads off the payload and
        // leaves without a read; a step it nominated once is never
        // nominated by it again, so the stranded-review return ends the
        // loop at the station.
        (
            "jobs.nominate_car_reviewer",
            vec!["jobs.step.updated", "step.assigned.*", "jobs.job.created"],
        ),
        // The oldest untriaged backlog nominated to the same seat on a
        // clock (backlog 69461314): the same conditional door, so the
        // same two marks. It fires on a schedule, never on an event, so
        // no marker it emits can re-enter it.
        (
            "jobs.nominate_untriaged_batch",
            vec!["jobs.step.updated", "step.assigned.*"],
        ),
        // Ready folds offered as one batch (84d94505): the same door on
        // a schedule, so the same two marks.
        (
            "jobs.offer_ready_batch",
            vec!["jobs.step.updated", "step.assigned.*"],
        ),
        // The same release for a hold the step's pinned executor
        // declaration refuses (231cb747): the merge, then the status, so
        // `jobs.step.updated` only. It listens on `step.assigned.*`, and
        // a release assigns nobody, so it never announces the marker it
        // reacts to; a lane nominating the holder back is met once and
        // then named, not released again (the handler's loop guard).
        ("jobs.release_executor_refused", vec!["jobs.step.updated"]),
        // The stranded-review return (eb86a174): a stamp of the car's
        // `built_by` when only its run named the builder
        // (`jobs.job.updated`), then the step's one return
        // (`jobs.step.updated`). Its twin listens on `step.assigned.*`
        // (c9cbf382), and a return assigns nobody, so it never announces
        // that marker; the returned step is taken by a pull, an actor's
        // act.
        (
            "jobs.return_stranded_review",
            vec!["jobs.job.updated", "jobs.step.updated"],
        ),
        // The urgent-item watch (9788e22d): the same release for an
        // urgent item's build claimed with no open run and no car in
        // flight (`jobs.step.updated`, the merge then the status), and
        // an outstanding rescope request on the long item itself
        // (`jobs.job.updated`, design 47c74967 D2), as is a priority
        // that lapses one band down (fe4a08fc D4). The conditional
        // receipt marker triggers no rule.
        (
            "jobs.urgent_item_watch",
            vec!["jobs.step.updated", "jobs.job.updated"],
        ),
        // An urgent item owing only its proof (0e13e3b4): one priority
        // move down, and one back, through the priority door.
        ("jobs.proof_only_priority", vec!["jobs.job.updated"]),
        // The idle-actor watch (861360bc): one alarm per agent holding
        // a ready urgent nomination with no run open or moved inside
        // its bound (`jobs.job.created`), plus an immutable first-wait
        // observation. Neither fact completes the nomination it watches;
        // the owner's direct message beside the alarm (35dabc3d) is a
        // sink.
        (
            "jobs.idle_actor_watch",
            vec!["jobs.job.created", boss_jobs::events::STEP_FIRST_RECORDED],
        ),
        // The silent-session watch (628dc540): one alarm per agent
        // holding claimed work whose open session has had no write of its
        // own for the bound (`jobs.job.created`), withdrawn at the step
        // its alarm waits on when the session is written again
        // (`jobs.step.completed`), or told so on the packet
        // (`jobs.job.updated`) once a person has routed it — the same
        // three facts as the agent-step overdue alarm above. Every write
        // is to its OWN alarm, never to a work-session, so it cannot
        // clear the condition it watches; the owner's direct message
        // beside the alarm (35dabc3d) is a sink.
        (
            "jobs.silent_session_watch",
            vec![
                "jobs.job.created",
                "jobs.job.updated",
                "jobs.step.completed",
            ],
        ),
        // A legacy release grant or an auto_release refusal note updates
        // Review (0cfc57e6). The same handler can wake on that update:
        // its next pass sees the lifted hold or the recorded refusal.
        // The phased transfer (047a657c, review F6) updates both rows,
        // completes Review and readies Release. Their pinned step kinds
        // supply the suffixes of the done and ready topics.
        (
            "jobs.release_on_review",
            vec![
                boss_jobs::events::STEP_UPDATED,
                boss_jobs::events::STEP_COMPLETED,
                "step.done.*",
                "step.ready.*",
            ],
        ),
        // The same verdict's CHANGES half (c2b21676): the item's build
        // released and its `returned_for_changes` note, both
        // `jobs.step.updated` on a backlog-item's open `build`. It names
        // nobody (efe5454e; from be65f8ef it nominated the builder seat
        // and so emitted `step.assigned.*` too). The rules on
        // `jobs.step.updated` read a `review` step's hold, a `run` step,
        // or a step ending, so none wakes on a build; nothing re-enters
        // this handler, whose trigger is a reviewer run's own write.
        ("jobs.changes_return_the_build", vec!["jobs.step.updated"]),
        // Its hourly twin (205ce78a): the same release and note on the
        // item's build, plus one alarm per unrepaired car
        // (`jobs.job.created`) and the owner's direct message, a sink.
        // A clock rule, so nothing it writes re-enters it.
        (
            "jobs.changes_repair_watch",
            vec!["jobs.step.updated", "jobs.job.created"],
        ),
        (
            "jobs.changes_alarm_retirement",
            vec![
                boss_jobs::events::STEP_UPDATED,
                boss_jobs::events::STEP_COMPLETED,
                "step.done.*",
                "step.ready.*",
            ],
        ),
        // The dock-red half (8f3d731a): the same release and note on the
        // item's build. Its trigger is a CAR's own write — the conductor's
        // returned red — and nothing here writes a car.
        ("jobs.dock_red_returns_the_build", vec!["jobs.step.updated"]),
        ("gate.resolve", vec!["jobs.step.completed"]),
        ("packaging.allocate", vec!["jobs.step.completed"]),
        // The packet-loss census (migration 152): reads the whole
        // board through the jobs API and lands one
        // `jobs.network.census` event per firing via the census door.
        // No rule listens on that topic — the series is for lenses,
        // not for the cascade — so the loop terminates here by design
        // (packet-loss.md Q2: report first, raise later).
        ("network.census", vec!["jobs.network.census"]),
        // The estate comparison (59ef456a): fires on each
        // `jobs.estate.observed`, reads the registry through the jobs
        // API, and lands one `jobs.estate.compared` event via the
        // comparison door. No rule listens on that topic — the series
        // is for lenses and for calibrating the eventual raiser, so
        // the loop terminates here by design, same as the census.
        ("estate.compare", vec!["jobs.estate.compared"]),
        // The raiser on that series (a5adfb99): it POSTs an urgent
        // backlog-item when a hard finding persists or a watched series
        // goes stale, and nothing else — the dedup read is a GET and a
        // non-raise is a no-op. A backlog-item write, so it cannot make
        // the estate series it watches look any different, and the loop
        // terminates at the operator's queue by design (delivery beyond
        // the queue is channel work, not this handler's).
        ("estate.alarm", vec!["jobs.job.created"]),
        // The raiser's closing half (ef421cd3): when a finding has
        // been absent N consecutive comparisons, it completes the
        // alarm packet's triage step (`jobs.step.completed`, which
        // carries the backlog-item to its `stale` terminal) and
        // merges `recovered_at` onto the packet (`jobs.job.updated`).
        // Both are backlog-item writes; neither can make the estate
        // series it reads look any different, so the loop ends at
        // the packet the same way the raiser's does.
        (
            "estate.recover",
            vec!["jobs.step.completed", "jobs.job.updated"],
        ),
        // The cadence silence sweep (ecca2f43): a daily clock rule
        // that reconciles each DECLARED cadence against the newest
        // ACTUAL packet of that kind. Three writes, all through the
        // jobs API — it FILES an alarm (`jobs.job.created`), REFRESHES
        // a standing one's metadata (`jobs.job.updated`), and CLOSES
        // its own alarm when the kind comes back by completing the
        // packet's triage step (`jobs.step.completed`, which carries
        // the backlog-item to its `stale` terminal). Every one of them
        // is a backlog-item write, so the only rule that can re-enter
        // on them is the backlog-item advance rule, and none of that
        // reaches a maintenance kind: the sweep cannot make the
        // cadences it watches look busier.
        (
            "cadence.silence.sweep",
            vec![
                "jobs.job.created",
                "jobs.job.updated",
                "jobs.step.completed",
            ],
        ),
        (
            "cadence.board_lock_alarm",
            vec![
                "jobs.job.created",
                "jobs.job.updated",
                "jobs.step.completed",
            ],
        ),
        (
            "jobs.station_dead_end_alarm",
            vec![
                "jobs.job.created",
                "jobs.job.updated",
                "jobs.step.completed",
            ],
        ),
        (
            "jobs.station_feed_alarm",
            vec!["jobs.job.created", "jobs.job.updated"],
        ),
        // The credential broker (7ee101aa): fires on a rotation
        // packet's scope step, speaks to the forge admin API + the
        // k8s Secret store, and records issue/install/verify/revoke
        // by completing that same packet's steps — so its only
        // in-system emission is `jobs.step.completed`, same as the
        // other step-completing executors above. Deliberately NOT
        // `step.done.credential-rotation`: the steps it completes are
        // `task` kind, so the loop cannot re-enter its own trigger. Its
        // second trigger, `step.done.credential-delivery` (an off-host
        // credential's `delivered` step, design 1c90d183), is completed
        // by the forge host's deposit, never by this handler — the same
        // argument holds.
        ("credential.rotate.forgejo", vec!["jobs.step.completed"]),
        // The same handler under its registry-proof name (backlog
        // 683d7fe9): one code path, so the same emission and the same
        // argument — it completes `task` steps of the packet that fired
        // it, never a credential-rotation or credential-delivery step.
        (
            "credential.rotate.forgejo-registry",
            vec!["jobs.step.completed"],
        ),
        // Installation diagnostics (99a2649d) record immutable evidence
        // through the first-record door, then complete the task. The
        // read grants no permission and emits no credential lifecycle fact.
        (
            "credential.observe.github-installation",
            vec![
                "jobs.step.first_recorded",
                "jobs.step.updated",
                "jobs.step.completed",
            ],
        ),
        // Same shape, second issuer (04e5f833): completes `task`
        // steps of the rotation packet, never a credential-rotation
        // step, so it cannot re-enter its own trigger.
        (
            "credential.rotate.cloudflare-tunnel",
            vec!["jobs.step.completed"],
        ),
        // Third issuer, same shape (design 76155676): on a rotation
        // packet it completes that packet's `task` steps, never a
        // credential-rotation step. Its clock firing (`phase =
        // "refresh"`) completes no step at all — it writes the Secret
        // and records `credential.installed` through the registry's
        // rotation door, a kind no rule listens on.
        (
            "credential.rotate.github-app-installation",
            vec!["jobs.step.completed"],
        ),
        // Fourth, the ops runner's credential (backlog 1e50e66b): on a
        // rotation packet it completes that packet's `task` steps (issue,
        // install, verify on the scope firing; revoke on the delivery
        // firing), never a credential-rotation or credential-delivery
        // step — the host's deposit completes `delivered` — so it cannot
        // re-enter either trigger.
        ("credential.rotate.ops-runner", vec!["jobs.step.completed"]),
        (
            "credential.prepare.ssh-deposit",
            vec!["jobs.step.completed"],
        ),
        // Fifth, the estate machine token (design 6805c764, car 3): on a
        // rotation packet it completes that packet's `task` steps, never
        // a credential-rotation step; its clock firing (`phase =
        // "advance"`) advances the same packets and files nothing.
        ("credential.rotate.self-issued", vec!["jobs.step.completed"]),
        // Sixth, a lifecycle observer's first credential (backlog
        // 7bfa8db1, design 38d4db5b Q1): on the scope firing it completes
        // the packet's `task` steps (issue, install, verify, revoke with
        // nothing to revoke), never a credential-rotation step, so it
        // cannot re-enter its trigger; a rotation it refuses completes
        // nothing.
        (
            "credential.rotate.lifecycle-observer",
            vec!["jobs.step.completed"],
        ),
        // Seventh, a factory seat launcher's first credential (backlog
        // 7bfa8db1, design b1a57de0 option A): the sixth's walk behind the
        // launcher's door, so the same emission and the same argument.
        ("credential.rotate.launcher", vec!["jobs.step.completed"]),
        // The zone observer (5e58922c): fires on a dns-zone-observation
        // packet's `observe` step, reads the zone with the broker's
        // Cloudflare root token, runs the tree's comparator, and
        // completes that same `task` step with the verdicts — so it
        // cannot re-enter its own trigger. On DRIFT/ABSENT it also files
        // (`jobs.job.created`) or refreshes (`jobs.job.updated`) the
        // `dns_drift:<zone>` estate alarm, a backlog-item write that ends
        // at the operator's queue the way estate.alarm's does.
        (
            "dns.observe",
            vec![
                "jobs.step.completed",
                "jobs.job.created",
                "jobs.job.updated",
            ],
        ),
        // The sensor poll (14c9b2ad): a five-minute clock rule that reads
        // the sensor registry and each due sensor's SOURCE outside BOSS
        // (Stripe's charges), records readings outside the audit log,
        // and OPENS one packet per new reading of the kind the sensor
        // row declares (`jobs.job.created`) — the audit-log fact. An
        // unreadable sensor files (`jobs.job.created`) or refreshes
        // (`jobs.job.updated`) the `sensor_unreadable:<id>` estate alarm
        // and the next good read closes it through its triage step
        // (`jobs.step.completed`). Nothing it emits reaches a clock, so
        // it cannot re-enter its own trigger; the opened packet's own
        // protocol carries on from there.
        (
            "sensor.poll",
            vec![
                "jobs.job.created",
                "jobs.job.updated",
                "jobs.step.completed",
            ],
        ),
        // The packet-size sensor (design 6ab85352, car 77abd055): it
        // reads up to two bounded pages per status of one Job kind
        // through GET /api/jobs and logs the counts, and writes nothing,
        // so it is a read-only sink. Missing until backlog 2ac54c04,
        // which `boss tenant check` read as an unknown handler.
        ("sensor.packet_budget.poll", vec![]),
        // The ops-runner queue watch (a45b38c1): a five-minute clock rule
        // that reads the open ops-request queue and, per host whose
        // oldest waiting request is past the bound, files
        // (`jobs.job.created`) or refreshes (`jobs.job.updated`) the
        // `ops_queue:<host>` estate alarm, withdrawing it through the
        // step it waits on (`jobs.step.completed`) once the queue
        // drains. Every write is a backlog-item write; it never writes
        // an ops-request, so it cannot make the queue it watches move.
        (
            "ops.queue.alarm",
            vec![
                "jobs.job.created",
                "jobs.job.updated",
                "jobs.step.completed",
            ],
        ),
        // The build node's capacity alarm (2b7c78f8): a closed
        // check-pod-scheduling request files (`jobs.job.created`) or
        // appends to (`jobs.job.updated`) its `capacity:`, `placement:`
        // or `unknown:` alarm, writes its generation on the step a clear
        // would complete (`jobs.step.updated`, a8151276), withdraws one at
        // its waiting step (`jobs.step.completed`, which may close the
        // backlog-item), and notes the request (`jobs.job.updated`). A
        // closed backlog-item is not an ops-request of its verb, so the
        // close it causes judges nothing.
        (
            "ops.scheduling.alarm",
            vec![
                "jobs.job.created",
                "jobs.job.updated",
                "jobs.step.updated",
                "jobs.step.completed",
            ],
        ),
        // Takes a wait off a step and keeps what it was: a metadata write.
        ("jobs.end_wait_on_flag", vec!["jobs.step.updated"]),
        // Completes the signed packet's own `apply` step; the policy write
        // beside it is no job event.
        ("policy.apply_signed_change", vec!["jobs.step.completed"]),
        // The coverage backstop (design 1c4e42e1): an hourly clock rule
        // that reads the policy service's coverage and files
        // (`jobs.job.created`) one backlog-item alarm per control no
        // real person holds, and withdraws it through the step the
        // alarm waits on (`jobs.step.completed`) or a note
        // (`jobs.job.updated`) once the control is held. Every write is
        // to its OWN alarm; it grants and refuses nothing.
        (
            "policy.coverage.alarm",
            vec![
                "jobs.job.created",
                "jobs.job.updated",
                "jobs.step.completed",
            ],
        ),
        // The lapsed-grant watch (backlog b8e75382 R3): the same shape
        // as the coverage backstop — an hourly read of the policy
        // check's refusal tally that files (`jobs.job.created`) at most
        // one alarm per finding and withdraws it through its step
        // (`jobs.step.completed`) or a note (`jobs.job.updated`). Every
        // write is to its OWN alarm; it grants and refuses nothing.
        (
            "policy.check.refusals.alarm",
            vec![
                "jobs.job.created",
                "jobs.job.updated",
                "jobs.step.completed",
            ],
        ),
        // The watch on asks (backlog d653e090): an hourly read of the
        // machine gate's durable window that files (`jobs.job.created`)
        // at most one alarm for asks from a caller nobody expects and
        // adds a later one to it (`jobs.job.updated`), and withdraws its
        // own unreadable alarm through its step (`jobs.step.completed`).
        // Every write is to its OWN alarm; it grants and refuses nothing.
        (
            "machine.gate.asked.alarm",
            vec![
                "jobs.job.created",
                "jobs.job.updated",
                "jobs.step.completed",
            ],
        ),
        ("messages.notify", vec![]),
        // Tells the filer how their packet ended. A sink, like every
        // other notifier — the message is the end of the cascade, not
        // a new branch of it.
        ("messages.notify_job_terminal", vec![]),
        // Archives the unread SIGNALS about a job when it closes
        // (rule expire-signals-on-job-closed, migration 128). A sink:
        // it records messages.message.archived per row it touches, and
        // no dispatcher rule listens on that topic — archiving a stale
        // notification must not wake anything up, which is the whole
        // point of archiving it.
        ("messages.expire_for_job", vec![]),
        // Archives the step notifier's unread notices — directs
        // included — when their step ends or their job closes (rules
        // expire-notices-on-step-ended / -on-job-closed, backlog
        // 0b2bac00). A sink for the same reason as the one above.
        ("messages.expire_notices", vec![]),
        ("webhook.notify", vec![]),
    ])
}

/// The non-rule edges that complete the cascade: jobs-api step-lifecycle
/// mechanics + the AR collections loop.
///
/// Every jobs-API topic here is spelled through `boss_jobs::events`, so a
/// renamed kind fails to compile rather than draw an edge nothing travels.
/// The `step.<family>.*` topics have no constant — boss-jobs formats them
/// per step kind — so the test
/// `the_step_families_the_jobs_api_publishes_are_the_system_edges_heads`
/// holds them equal to the families its source publishes, and
/// `every_shipped_trigger_has_something_upstream` holds the whole list to
/// the rule directory (CLAUDE.md §9a). Until backlog cf13bd12 this was
/// five hand rows pinned only by `!is_empty()`, and it missed
/// `jobs.job.closed` and `step.assigned.*`: 23 of 46 event-triggered
/// rules drew on /it/registry/dispatcher with nothing upstream, the
/// largest trigger class among them, so no loop that closes through a
/// packet's closure was drawn or lit as a cycle.
pub fn system_edges() -> Vec<SystemEdge> {
    use boss_jobs::events::{
        JOB_CLOSED, JOB_CREATED, JOB_UPDATED, STATION_FRAME_POPPED, STEP_COMPLETED, STEP_HOLD_LOST,
        STEP_UPDATED,
    };
    vec![
        SystemEdge {
            from: JOB_CREATED,
            to: "step.ready.*",
            kind: "jobs-api",
            label: "a new Job's entry steps become ready",
        },
        SystemEdge {
            from: STEP_COMPLETED,
            to: "step.done.*",
            kind: "jobs-api",
            label: "a completed step emits its done topic",
        },
        SystemEdge {
            from: STEP_COMPLETED,
            to: "step.ready.*",
            kind: "jobs-api",
            label: "completing a step readies its dependents",
        },
        // A claimed step's exit returns its allocation in the same
        // transaction (`flow_resources::exit_event`) — the event
        // `jobs-reoffer-waiting-on-release` listens on (backlog
        // 587f395a). Completion is the common exit; a release to ready, a
        // skip and the packet's close or cancel record the same fact.
        SystemEdge {
            from: STEP_COMPLETED,
            to: boss_jobs::flow_resources::RELEASED,
            kind: "jobs-api",
            label: "a claimed step's exit returns its pool allocation",
        },
        // A Job PUT re-evaluates readiness against the pinned Workflow,
        // so a metadata write wakes a metadata-gated step in the same
        // transaction (`reevaluate_and_persist`, aa9980c8) — the edge
        // `jobs.clear_waiting` exists to travel.
        SystemEdge {
            from: JOB_UPDATED,
            to: "step.ready.*",
            kind: "jobs-api",
            label: "a metadata write wakes a metadata-gated step",
        },
        // Completing a terminal step closes its packet, and so does the
        // all-steps-terminal catch-all (both in boss-jobs http/steps.rs).
        // No handler closes a Job by a status PUT — the third close site
        // is an operator's — so the step completion is the only in-system
        // cause, and it is the one every rule on the close travels.
        SystemEdge {
            from: STEP_COMPLETED,
            to: JOB_CLOSED,
            kind: "jobs-api",
            label: "completing a terminal step closes its packet",
        },
        // The dispatcher's own assignment loop (dispatcher.rs, not a
        // rule) places a ready, unassigned step with an executor through
        // a step PUT, and the jobs API marks the assignee change. A claim
        // by an actor is the same marker from outside the rule set.
        SystemEdge {
            from: "step.ready.*",
            to: "step.assigned.*",
            kind: "jobs-api",
            label: "the assignment loop places a ready step with an executor",
        },
        // A start re-asserts its step's calendar hold after a racing
        // start, and when another reservation took that time in the gap
        // the step write records the loss (boss-jobs http/steps.rs
        // `record_lost_hold`, backlog 4bdb8150) — the event the rule
        // `open-a-packet-when-a-step-loses-its-hold` listens on.
        SystemEdge {
            from: STEP_UPDATED,
            to: STEP_HOLD_LOST,
            kind: "jobs-api",
            label: "a start whose re-held time another reservation took records the lost hold",
        },
        // Completing a station frame's terminal step returns the frame
        // (boss-jobs http/steps.rs `return_station_frames`), and the pop
        // records how the parent routed the outcome: the event the rule
        // `an-unrouted-station-return-is-alarmed` listens on (aae79d4d).
        SystemEdge {
            from: STEP_COMPLETED,
            to: STATION_FRAME_POPPED,
            kind: "jobs-api",
            label: "completing a station frame's terminal step returns the frame",
        },
        SystemEdge {
            from: "commerce.invoice.created",
            to: "commerce.invoice.paid",
            kind: "external",
            label: "the counterparty settles the invoice",
        },
        SystemEdge {
            from: "commerce.invoice.created",
            to: "commerce.invoice.past_due",
            kind: "external",
            label: "the invoice goes unpaid past terms",
        },
    ]
}

/// A topic that re-enters the rule set from OUTSIDE it — no handler and
/// no jobs-API mechanic causes it — so the graph draws it as a root, and
/// that root is true. Declared rather than left implicit so
/// `every_shipped_trigger_has_something_upstream` can tell a real root
/// from a missing edge (backlog cf13bd12).
#[derive(Debug, Clone, Serialize)]
pub struct OutsideOrigin {
    pub topic: &'static str,
    /// Who records it, in words.
    pub label: &'static str,
}

pub const OUTSIDE_ORIGINS: &[OutsideOrigin] = &[
    OutsideOrigin {
        // Each host's observer (infra/estate/observe-lib.sh) POSTs what it
        // found to /api/estate/observation on its own timer; nothing a rule
        // does causes an observation (59ef456a).
        topic: boss_jobs::events::ESTATE_OBSERVED,
        label: "a host's estate observer records what machines it found",
    },
    OutsideOrigin {
        // The outbox relay stages this when NATS refuses one event
        // outright (over max_payload, invalid subject) and it sets the
        // row aside; the cause is the bus, not any rule (e4019cbc,
        // landed on #770 without this entry — 923e42e1).
        topic: boss_events::outbox::DEAD_LETTERED_KIND,
        label: "the outbox relay sets aside an event the bus refused",
    },
    OutsideOrigin {
        // An operator's `boss events redeliver <outbox id>` puts a dead
        // letter back on the relay's queue and records this; the cause
        // is a person's act on boss-events, not any rule (e22b692e,
        // read back onto the item by ac0a0abd).
        topic: boss_events::outbox::REDELIVERED_KIND,
        label: "an operator redelivers a dead-lettered event",
    },
    OutsideOrigin {
        // The same verb's `--resolve` arm: the dead letter stays off the
        // bus by an operator's recorded decision (e22b692e, ac0a0abd).
        topic: boss_events::outbox::RESOLVED_KIND,
        label: "an operator resolves a dead letter as audit-only",
    },
    OutsideOrigin {
        // A person answers the question a flag asks, at the flag's answer
        // door on the jobs API; no rule clears one (0c41987b).
        topic: boss_jobs::flags::CLEARED,
        label: "a person answers a flag on a job",
    },
];

/// Everything this build declares about the handlers it registers, in the
/// one shape core's read surface serves ([`boss_dispatcher::http::HttpState`]).
pub fn cascade() -> Cascade {
    Cascade {
        handler_emits: handler_emits(),
        system_edges: system_edges(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_dispatcher::rules::registry::{TopicPattern, parse_raw_path};
    use std::collections::BTreeSet;
    use std::path::Path;

    /// Either side may be the wildcard, exactly as the page's
    /// `topicMatch(p, trg) || topicMatch(trg, p)` joins them.
    fn topics_meet(a: &str, b: &str) -> bool {
        let one_way = |p: &str, t: &str| TopicPattern::parse(p).is_ok_and(|p| p.matches(t));
        a == b || one_way(a, b) || one_way(b, a)
    }

    /// The event kinds boss-jobs declares, read from the files that
    /// declare them (`pub const NAME: &str = "..."`), plus the resource
    /// facts, which their producer declares as one roster
    /// (`flow_resources::FACT_KINDS`, read compiled rather than parsed:
    /// that file's other string constants are metadata keys, not kinds).
    /// `jobs.step.released` lives there, and the re-offer rule listens on
    /// it (backlog 587f395a).
    fn jobs_declared_kinds() -> BTreeSet<String> {
        // `events.rs` holds the packet and step kinds; the lease lifecycle
        // kinds car 2b added live beside their contract in
        // `resource_leases.rs`, and the sweep handler emits one of them
        // (backlog 3aeaf08c).
        let re = regex::Regex::new(r#"(?m)^pub const [A-Z_]+: &str = "([^"]+)";"#).expect("regex");
        let mut kinds: BTreeSet<String> = ["events.rs", "resource_leases.rs"]
            .into_iter()
            .flat_map(|file| {
                let path = boss_testing::repo_root()
                    .join("crates/core/boss-jobs/src")
                    .join(file);
                let src = std::fs::read_to_string(&path)
                    .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
                re.captures_iter(&src)
                    .map(|c| c[1].to_string())
                    .collect::<Vec<_>>()
            })
            .collect();
        kinds.extend(
            boss_jobs::flow_resources::FACT_KINDS
                .iter()
                .map(|k| (*k).to_string()),
        );
        // A flag's two kinds live beside their contract in `flags.rs`, whose
        // other constants are keys, so they too are read compiled (0c41987b).
        kinds.extend([boss_jobs::flags::RAISED, boss_jobs::flags::CLEARED].map(str::to_string));
        assert!(
            kinds.contains("jobs.job.closed") && kinds.contains("jobs.step.resource_lease_expired"),
            "events.rs + resource_leases.rs parse found {kinds:?}"
        );
        kinds
    }

    /// The per-step-kind topic families the jobs API publishes
    /// (`format!("step.<family>.{}", kind)`), as the wildcard a rule
    /// subscribes with. No constant names them, so the publishing
    /// source is the definition.
    fn jobs_step_families() -> BTreeSet<String> {
        fn walk(dir: &Path, re: &regex::Regex, out: &mut BTreeSet<String>) {
            let entries =
                std::fs::read_dir(dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display()));
            for entry in entries {
                let path = entry.expect("a dir entry").path();
                if path.is_dir() {
                    walk(&path, re, out);
                } else if path.extension().is_some_and(|x| x == "rs") {
                    let src = std::fs::read_to_string(&path)
                        .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
                    out.extend(re.captures_iter(&src).map(|c| format!("step.{}.*", &c[1])));
                }
            }
        }
        let re = regex::Regex::new(r#"format!\(\s*"step\.([a-z_-]+)\.\{"#).expect("regex");
        let mut out = BTreeSet::new();
        walk(
            &boss_testing::repo_root().join("crates/core/boss-jobs/src"),
            &re,
            &mut out,
        );
        assert!(out.contains("step.done.*"), "boss-jobs scan found {out:?}");
        out
    }

    /// Backlog cf13bd12: /it/registry/dispatcher drew 23 of 46
    /// event-triggered rules with nothing upstream, because
    /// `system_edges` was a hand list that missed `jobs.job.closed` and
    /// `step.assigned.*`, and its only test was `!is_empty()`. Every
    /// topic a shipped rule listens on must now be caused by something
    /// the graph draws — a handler's emit, a system edge — or be named
    /// an outside origin, so a root on the page is a true root.
    // tree-wide pin — it reads every rule under infra/dispatcher/rules
    // through a call, not a literal, and scans crates/ for handler
    // emits, so a red it sees can ride in from any car or already sit on
    // main; every scoped gate, car and train, runs it (`tree_wide_pins`
    // in infra/gate.sh; backlog 757a67bd, #770 landed red past two).
    #[test]
    fn every_shipped_trigger_has_something_upstream() {
        let path = boss_testing::dispatcher_rules_dir();
        let raw = parse_raw_path(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let produced: Vec<&str> = handler_emits()
            .into_values()
            .flatten()
            .chain(system_edges().into_iter().map(|e| e.to))
            .chain(OUTSIDE_ORIGINS.iter().map(|o| o.topic))
            .collect();
        let orphans: BTreeSet<String> = raw
            .rules
            .iter()
            .filter_map(|r| r.on_event.as_deref().map(|t| (t, r.name.as_str())))
            .filter(|(t, _)| !produced.iter().any(|p| topics_meet(p, t)))
            .map(|(t, name)| format!("{t} (rule {name})"))
            .collect();
        assert!(
            orphans.is_empty(),
            "these triggers have nothing upstream — add the system edge that causes each, \
             or name it in OUTSIDE_ORIGINS: {orphans:#?}"
        );
    }

    /// The step-topic families are the half of the jobs API's output no
    /// constant names; each one it publishes must be the head of a
    /// jobs-api system edge, and every such edge must name one it
    /// publishes — an equality, so a new family reds here by name.
    #[test]
    fn the_step_families_the_jobs_api_publishes_are_the_system_edges_heads() {
        let published = jobs_step_families();
        let drawn: BTreeSet<String> = system_edges()
            .into_iter()
            .filter(|e| e.kind == "jobs-api" && e.to.starts_with("step."))
            .map(|e| e.to.to_string())
            .collect();
        let undrawn: Vec<_> = published.difference(&drawn).collect();
        let stale: Vec<_> = drawn.difference(&published).collect();
        assert!(
            undrawn.is_empty() && stale.is_empty(),
            "published by boss-jobs but no system edge leads to it: {undrawn:?}; \
             a system edge leads to it but boss-jobs never publishes it: {stale:?}"
        );
    }

    /// Every jobs-API topic the cascade names — either end of a
    /// jobs-api edge, a handler's `jobs.*` emit, a `jobs.*` outside origin —
    /// is a kind boss-jobs declares, so a renamed or invented topic
    /// cannot draw an edge nothing travels.
    #[test]
    fn every_jobs_topic_the_cascade_names_is_one_boss_jobs_publishes() {
        let declared = jobs_declared_kinds();
        let families = jobs_step_families();
        let is_published = |t: &str| declared.contains(t) || families.contains(t);
        let named: BTreeSet<&str> = system_edges()
            .into_iter()
            .filter(|e| e.kind == "jobs-api")
            .flat_map(|e| [e.from, e.to])
            .chain(
                handler_emits()
                    .into_values()
                    .flatten()
                    .filter(|t| t.starts_with("jobs.")),
            )
            // An outside origin need not be a jobs topic: the outbox's
            // dead letter is boss-events' own (923e42e1), named there by
            // constant, so only the jobs.* ones are this test's to check.
            .chain(
                OUTSIDE_ORIGINS
                    .iter()
                    .map(|o| o.topic)
                    .filter(|t| t.starts_with("jobs.")),
            )
            .collect();
        let unknown: Vec<_> = named.into_iter().filter(|t| !is_published(t)).collect();
        assert!(
            unknown.is_empty(),
            "named in the cascade, published by no boss-jobs site: {unknown:?}"
        );
    }

    #[test]
    fn the_restock_loop_edge_and_a_sink_are_present() {
        let emits = handler_emits();
        // The load-bearing loop: parts.consume → inventory.item.consumed.
        assert!(
            emits["inventory.parts.consume"].contains(&"inventory.item.consumed"),
            "restock loop edge must be present"
        );
        assert!(emits["messages.notify"].is_empty(), "notifier is a sink");
    }

    #[test]
    fn release_on_review_maps_the_phased_transfer_markers() {
        let cascade = cascade();
        let topics: BTreeSet<_> = cascade.handler_emits["jobs.release_on_review"]
            .iter()
            .copied()
            .collect();
        assert_eq!(
            topics,
            BTreeSet::from([
                boss_jobs::events::STEP_UPDATED,
                boss_jobs::events::STEP_COMPLETED,
                "step.done.*",
                "step.ready.*",
            ])
        );
    }

    /// The handler names the binary registers, read from its source: each
    /// `handlers.register(<Type>::<ctor>(…))` call in
    /// `src/bin/boss_dispatcher.rs`, resolved to the `fn name` of that
    /// type's `impl Handler` — a literal, a const in the same file, or,
    /// for a type that takes its name as an argument (`BillPaymentBatch`),
    /// the literal the call passes. A call or a body this cannot read
    /// panics naming it, so the pin goes red rather than quietly
    /// shrinking the roster it compares.
    fn registered_handler_names() -> BTreeSet<String> {
        fn sources(dir: &Path, out: &mut Vec<(std::path::PathBuf, String)>) {
            let entries =
                std::fs::read_dir(dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display()));
            for entry in entries {
                let path = entry.expect("a dir entry").path();
                if path.is_dir() {
                    sources(&path, out);
                } else if path.extension().is_some_and(|x| x == "rs") {
                    let src = std::fs::read_to_string(&path)
                        .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
                    out.push((path, src));
                }
            }
        }
        let root = boss_testing::repo_root();
        let crate_dir = root.join("crates/orchestrators/boss-dispatcher-handlers");
        let bin_path = crate_dir.join("src/bin/boss_dispatcher.rs");
        let bin = std::fs::read_to_string(&bin_path)
            .unwrap_or_else(|e| panic!("read {}: {e}", bin_path.display()));
        // Handlers live in this crate, and `jobs.spawn` in core's rules.
        let mut files = Vec::new();
        sources(&crate_dir.join("src/handlers"), &mut files);
        sources(
            &root.join("crates/core/boss-dispatcher/src/rules"),
            &mut files,
        );

        let call = regex::Regex::new(
            r"handlers\.register\(\s*(?:[a-z_]+::)*([A-Z][A-Za-z0-9]*)::[a-z_]+\(",
        )
        .expect("regex");
        let calls: Vec<_> = call.captures_iter(&bin).collect();
        assert_eq!(
            calls.len(),
            bin.matches("handlers.register(").count(),
            "a handlers.register call in {} is not `<Type>::<ctor>(…)`, \
             so this pin cannot name the handler it registers",
            bin_path.display()
        );
        let literal = regex::Regex::new(r#"^"([^"]+)"$"#).expect("regex");
        let dotted = regex::Regex::new(r#""([a-z_-]+(?:\.[a-z_-]+)+)""#).expect("regex");
        calls
            .iter()
            .flat_map(|c| {
                let ty = &c[1];
                let impl_re = regex::Regex::new(&format!(
                    r"impl (?:boss_dispatcher::rules::handler::)?Handler for {ty} \{{[\s\S]*?fn name\(&self\) -> &'static str \{{\s*([^}}]*?)\s*\}}"
                ))
                .expect("regex");
                let found: Vec<_> = files
                    .iter()
                    .filter_map(|(path, src)| {
                        impl_re
                            .captures(src)
                            .map(|m| (path, src, m[1].to_string()))
                    })
                    .collect();
                let [(path, src, body)] = found.as_slice() else {
                    panic!("expected one `impl Handler for {ty}`, found {}", found.len())
                };
                if let Some(m) = literal.captures(body) {
                    return vec![m[1].to_string()];
                }
                let konst = regex::Regex::new(&format!(
                    r#"const {}: &(?:'static )?str = "([^"]+)";"#,
                    regex::escape(body)
                ))
                .expect("regex");
                if let Some(m) = konst.captures(src) {
                    return vec![m[1].to_string()];
                }
                // The name is an argument: read it off this call, up to the
                // `)` that closes `handlers.register(`.
                let start = c.get(0).expect("whole match").start();
                let mut depth = 0usize;
                let end = bin[start..]
                    .char_indices()
                    .find_map(|(i, ch)| {
                        match ch {
                            '(' => depth += 1,
                            ')' if depth == 1 => return Some(start + i),
                            ')' => depth -= 1,
                            _ => {}
                        }
                        None
                    })
                    .unwrap_or_else(|| panic!("unclosed handlers.register({ty}…"));
                let passed: Vec<String> = dotted
                    .captures_iter(&bin[start..end])
                    .map(|m| m[1].to_string())
                    .collect();
                if !passed.is_empty() {
                    return passed;
                }
                // The name is a variant's (`self.proof.handler_name()`,
                // CredentialRotateForgejo): every name that method can
                // return, in the same file. Each of the type's calls gets
                // them all, and the set the caller builds is their union.
                let method = regex::Regex::new(r"(\w+)\(\)$")
                    .expect("regex")
                    .captures(body)
                    .map(|m| m[1].to_string());
                let returned: Vec<String> = method
                    .and_then(|m| {
                        regex::Regex::new(&format!(
                            r"fn {m}\(&?self\) -> &'static str \{{([\s\S]*?)\n    \}}"
                        ))
                        .expect("regex")
                        .captures(src)
                        .map(|f| {
                            dotted
                                .captures_iter(&f[1])
                                .map(|n| n[1].to_string())
                                .collect()
                        })
                    })
                    .unwrap_or_default();
                assert!(
                    !returned.is_empty(),
                    "cannot read the name {ty} registers under: its `fn name` in {} \
                     returns `{body}`, the register call passes no name, and no \
                     method of that name returns one",
                    path.display()
                );
                returned
            })
            .collect()
    }

    /// Backlog 2ac54c04: car 77abd055 registered
    /// `sensor.packet_budget.poll` and left it out of `handler_emits`,
    /// so `boss tenant check` called a rule naming it INVALID while the
    /// live publish door — which reads the registry itself — accepted
    /// it. The roster the binary registers and the keys of this map are
    /// one fact written twice (CLAUDE.md §9a), held equal here in both
    /// directions. `cascade_handlers_match_rules` checks only the
    /// handlers a rule already names, so it could not see a new handler
    /// before its first rule.
    #[test]
    fn handler_emits_lists_exactly_the_handlers_the_binary_registers() {
        let registered = registered_handler_names();
        let keyed: BTreeSet<String> = handler_emits().into_keys().map(str::to_string).collect();
        let unkeyed: Vec<_> = registered.difference(&keyed).collect();
        let unregistered: Vec<_> = keyed.difference(&registered).collect();
        assert!(
            unkeyed.is_empty() && unregistered.is_empty(),
            "registered by boss-dispatcher but missing from handler_emits(): {unkeyed:?}; \
             in handler_emits() but registered by nothing: {unregistered:?}"
        );
    }

    /// Drift guard: every handler the shipped registry references must
    /// have a `handler_emits` entry, so the cascade graph never silently
    /// drops a handler. Reads the real rule directory (its one
    /// definition, `boss_testing::dispatcher_rules_dir`) so it tracks
    /// the deployed registry, not a fixture.
    #[test]
    fn cascade_handlers_match_rules() {
        let path = boss_testing::dispatcher_rules_dir();
        let raw = parse_raw_path(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let emits = handler_emits();
        for rule in &raw.rules {
            for step in &rule.do_steps {
                assert!(
                    emits.contains_key(step.handler.as_str()),
                    "handler {:?} (rule {:?}) is missing from handler_emits()",
                    step.handler,
                    rule.name
                );
            }
        }
    }
}
