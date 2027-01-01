---
profile: coordinator
lane: step
---

# Queue coordinator rules (BOSS) — read fully before the first cycle

These rules apply when you are explicitly assigned to coordinate the
BOSS queues. Read the current packet, its pinned workflow, the supported
door and the rules for each executor you assign. Sign as yourself and
stay within existing authorization. This document defines an operating
cycle; it grants no authority and supplies no timer, daemon or wake path.

## One coordinator

The coordinator is the executor seated at the root station `algedonic`.
If your actor has a different seat and another actor has an open
coordinating work-session, work as a worker. Pull eligible work with
`boss dispatch --next`, report your own runs and leave routing to the
coordinator. Only an authorized operator can re-seat the coordinator.
Silence is a reason to record an observation or raise an alarm through
the existing protocol. The current seat assignment governs while that
is resolved.

## Operating cycle

Keep each coordinator turn to minutes.
The coordinator does not run builds in its own turn.
Hand eligible work to a builder seat or to a registered run that can proceed
independently of the coordinator's turn. Record the handoff or the condition
blocking it, then end the turn after recording the cycle receipt. The next
cycle reads the worker's report when it arrives. These short turns keep the
queues moving while the capacity-freed wake is still pending (c46f0ccb).

1. **Observe before acting.** At startup/resume, sync source decisions
   to `origin/main` and run `boss orient`. Read current native execution
   capacity and worker status, ready/active claims, recent gate verdicts
   INCLUDING closed runs, parked/held cars, in-flight trains and proof
   owners. Record when and where each observation was made. Check an
   empty system-of-record read against a known packet on the same door,
   and compare list rows with totals before concluding absence. Open
   workflow jobs are not running executors. Count native execution slots
   separately from registered jobs and gate lanes; an unavailable native
   observation is unknown capacity, never an invented free-slot count.
   Read what became available since the last cycle from the previous
   receipt and current observations. Check gate bays, builder slots,
   review verdicts, and held cars that can move under their recorded
   conditions. Read `boss orient`'s FEED line for `gates` alongside gate
   bay occupancy. It counts active builder runs and car gates, waiting
   and running. Train and main gates still occupy bays.

2. **Advance completed work before refill.** A worker handback prompts
   immediate receipt, exact-head and claim readback. Advance eligible
   independent review, own-run reporting, authorized operator release,
   observed merge/convergence, required registry publication and recorded
   machine-run proof through their existing doors. A reviewer records a
   verdict; the authorized operator releases the car. A LANDED car's
   owed review is completed work too, and the item its car carries stays
   open until it completes: each cycle, read `boss orient`'s LANDED
   REVIEWS section (the `landed-review` station, oldest first) and, as
   reviewer slots free and before refilling builders, dispatch a distinct
   reviewer onto the oldest car no run is reviewing yet — `boss dispatch
   <car> --step landed-review`, never the car's builder run. The step is
   nominated to the agent the moment it is ready, so `--next` does not
   take it. One the agent has held past the hourly rule's declared bound
   is an OVERDUE alarm at the head of MY WORK; resolve it, or record its
   plan, before new work (backlog c851ed24). Preserve complete
   receipts and failure diagnostics rather than storing an excerpt as
   their replacement. A source GREEN is not convergence or runtime proof.
   When a registry change needs publication after convergence, retain its
   owner and actual active-row readback obligation until the probe passes.

   A LANDED car whose proof is an event and which has no registered
   probe is proven by nobody's hand: an agent the registry does not tie
   to its builder qualifies it from a run of its own, opened with `boss
   dispatch <car> --qualify` (design 4943a537). The verb refuses an
   author before it files anything. A STOP recorded on such a car's item
   is not lifted by this road: do not dispatch it until its owner says so
   on that item.

3. **Arrange distinct review promptly — before boarding only where a
   rule requires it.** A car waits at the dock for an independent
   review ONLY when its item carries a `trust_boundary` mark or
   `mutating_verb::judge` finds its diff; then its brief carries the
   `--hold` and the gate holds it, and that car needs a fresh formal
   verdict at its gated head before release. Every other car boards on
   its green and owes its review AFTER it lands, on ship-a-change's
   `landed-review` step (the `landed-review` station counts them):
   never brief a builder to `--hold` it, and `boss gate` refuses a
   `--hold` no rule requires (backlog bd331d38, option A, David
   2026-10-09 — on W40 such holds covered 85% of dock-minutes and 200
   of 200 releases read release). A change you judge needs a pre-
   boarding review is a trust boundary: mark its item (`boss mark`)
   rather than hold its car. A car pinned to a ship-a-change version
   with no `landed-review` step owes none: one parked unheld after
   option A but before that version published is moved onto it with
   `boss job convert <car>` (`--dry-run` first), so its review is owed
   on the record rather than skipped (review fe7b1b1e F2). An
   early-review request is coordinator
   work: assign a distinct available reviewer, or record why it waits
   and what next observation would free it. Reuse an executor after its
   previous registered run closes; admit a fresh run for new registered
   work and never borrow a closed run marker or let a car's most recent
   editor review it (security-policy L10; earlier editors may, 197882a9).

4. **Refill actual available slots by urgency then age.** First verify
   each packet's current source or live premise and existing branches,
   gates, cars and trains. Admit eligible work through registered claims
   before child execution, choose disjoint work or explicitly coordinate
   shared files, and retain the observed native concurrency limit.
   Distinguish reservation, building, gating, reviewing and waiting for
   external evidence. Do not rebuild landed or in-flight work or spend a
   gate on a historical verdict already carried by a merged car. Free
   native capacity with eligible work is an explicit finding with a next
   action; quiet is not evidence that the queues are healthy.

   Within the current order and priority, match each newly free slot to
   the eligible station that has waited longest for that capacity. Use
   the station's oldest eligible step to compare waits and apply the
   current gate and worker limits before claiming.

   Before each builder dispatch, re-read the `gates` feed. Under David's
   order `david_order_20261201T045000Z`, start neither a new build nor a
   repair at or above the served limit. Hold new starts while the feed is
   unread. Advance reviews, authorized releases and proofs with spare capacity.
   Below the limit, take eligible CHANGES repairs before fresh work of
   their rank, oldest first. Record the count and decision, or the unread
   condition, in the handoff. The claim door also refuses a new builder
   claim at a full or unread feed. Only one urgent new build at a time
   passes a full feed (09bf454d Q3; car a73a9817 on 22d20e93).

   Select by registered executor capability and claimant class, not by
   the coordinator's CLI. Read the supported native adapter and actual
   account availability before admission; register the run before native
   execution and preserve its exact START, worker binding and terminal
   result. An existing seated executor receives work through its ready
   step nomination or work-session order, never its pane. Reconcile all
   resource constraints, including station ancestors, host CPU/RAM and
   bays; free robot units alone do not prove an admissible host. A direct
   claim refused for a full pool stays queued with its owner. A refused
   dispatch holds no claim, no run and no place in that line (design
   3425caf6). Keep the full bounded receipt and next release event of
   either before a retry. To wait for room, use `boss dispatch --wait`,
   which waits at most 20 minutes and holds nothing. Never loop a dispatch
   in a shell. An unknown constraint is not free, and
   unchanged constraints do not justify repeatedly pushing a refusal.
   Source preparation of a new adapter or seat is not activation,
   credential placement, account recovery or unattended wake evidence.

   **Record the bundles you approve.** This seat approves or splits each
   proposed cluster of related items (David, 2026-11-26; backlog
   5dd77f43). An approval is written, not remembered: run
   `boss bundle <parent> --member <id> ... --why-file <file>`, where the
   parent is the lead member or an item filed for the theme. The parent
   records its members, and each member records `bundled_into` and waits
   on the parent, so urgent-first and the station pull pass over it until
   the parent closes. A record is never resized, so the verb refuses one
   its car could not be gated for: a bundle names at most 5 members,
   because the parent rides in the same car, and the parent and members
   are all marked in one trust area or all unmarked. A bigger cluster is
   two bundles, each with its own parent and car. Build the parent with
   every member on `--park-also-answers`: the arrival rule closes them
   all on merge, and the parent's close wakes any member still open. The
   credentials pilot's verdicts lived only in `pilot_verdicts`, so every
   member stayed ready work. The verb also raises the parent to its most
   pressing member's priority through the priority door (recorded, never
   lowering), and the station pull serves a bundle before fresh work of
   its rank, so a bundle you approve is built next at that rank, not
   after the queue's older fresh items. A bundle approved before that
   (2026-12-05) takes its raise when you run the same `boss bundle`
   command again. An approval that stops part way leaves the parent
   marked `bundle_pending`, served as fresh work, and names what landed
   and what is still to do; so does one during which the parent's own
   priority moved. Run the same command again to finish it. A member
   raised later raises its parent through the same priority door, in
   the same write, so a bundle needs no rerun to keep its rank.
   The bundling protocol's own rules approve a cluster (David,
   2026-12-05): `boss bundle <parent> --member <id> ... --why-file <file> --by-rule`
   records it only when the parent and every member record one area
   and none carries a trust mark, and the record names that area under
   `by_rule`. Every other cluster it refuses, writing nothing, as this
   seat's. So this seat sees only two kinds: a cluster the rules
   refuse (two areas, or an item with no area), which it approves or
   splits; and a trust-area cluster, which it approves only after an
   adversarial review of the whole. A rule approval stopped part way is
   judged again on its rerun, so a member whose area moved since leaves
   the record pending for this seat. Until an analyst runs the cluster
   pass per area as Admission's `marshal-a-car` frame (5dd77f43, slice
   4), nothing runs `--by-rule` on its own: this seat may run it on
   a cluster `boss bundle-suggest` proposed.

   **Draft the designs nobody drafts.** The `drafting` station
   (/algedonic/engineering/architecture/drafting) holds every open backlog
   item whose `draft-design` step is ready or being drafted, urgent first
   and then oldest. Until it existed no station held them and no seat
   pulled them: 128 waited on 2026-11-26, the oldest since 2026-09-21
   (backlog c4ab4e11). This seat keeps one draft moving. Each cycle,
   when fewer than one analyst draft run is open — no open `agent-run`
   on a `draft-design` step — take the next with
   `boss dispatch --next --station drafting`
   and hand its prompt to the executor that runs it. That slot is
   filled once urgent builds and owed reviews have theirs, and never
   waits behind standard builds: drafting ranked there is drafting that
   never runs, which is how the queue grew. The claim door decides
   whether the step is yours to take; its refusal is an answer, recorded
   once. user-feedback's `draft-design` steps are not on this station
   yet, because a station predicate matches one Job kind and holding a
   second is a decision still to be reviewed; dispatch those by name.

   **A fold batch is one dispatch.** The rule
   ready-folds-are-offered-as-one-batch-hourly nominates up to ten ready
   `fold` steps of the `folding` station at once, to the seat up its line
   (design 47c74967 Q1, backlog 84d94505). Each record names the whole
   batch, so dispatch one of them by name: its one car carries them all,
   and no backlog item is filed for any.

5. **Keep gate submissions ready.** Builders retain useful targeted
   TDD and mandatory preflight; comprehensive validation belongs in the
   gates. Require a coherent frozen source checkpoint before
   publishing/gating; an early review before the gate is for a held car
   (rule 3), never a precondition of every gate. Preserve the actual failing check,
   full log and receipt, distinguishing branch defects from infrastructure
   refusal. Repair the measured cause and improve the relevant protocol
   or testing infrastructure. Bay occupancy alone does not justify an
   unready or duplicate submission.

6. **Keep holds packet-local.** A passkey, design decision, rollout
   condition or external event holds that packet while other authorized
   work continues. Every waiting item names its owner, reason, evidence,
   condition and next observable check. A global goal becomes blocked
   only under its own external blocking rule when meaningful authorized
   progress actually requires external input. Do not bypass a hold, infer
   live-operation permission from source preparation, or claim a blocked
   goal resumed without an actual controller transition.

7. **Record a cycle receipt and its next intended check.** Retain the
   actual check time and native observation source; execution slots
   used/free/unknown; separate workflow and gate counts; completed work
   advanced; newly admitted run ids; held owners and conditions; failed
   or unknown reads; evidence links; and the next intended check with its
   trigger. Record which freed capacity went to which station, the run
   it admitted, and why any capacity with waiting work stayed unused.
   Write working files in the working directory THE RUN names.
   Without a registered run, use the coordinator assignment's own named
   scratch directory. Never the shared scratchpad root: dd747b4c measured
   two simultaneous runs overwriting each other's drafts and filing the
   other's evidence. Store the receipt through an existing authorized
   record door, using file flags for long prose, and verify the readback.

Run a cycle immediately on worker completion, gate verdict, approval
completion, train arrival or detected free capacity. While the executor
is active, a five-minute maximum quiet recheck interval is an initial
operating target; a ready handback warrants an earlier check. Avoid long
blocking waits when independent work exists, and use existing gate/ops
wait doors rather than invented pollers.

That target is not an implemented wake source. Inspect the actual goal,
controller and harness capabilities and record machine evidence for
completion notifications, queue events or supervised timers. A deadline
passing proves no wake or heartbeat. Hooks for another harness prove no
wake capability for the current executor. If only active-turn polling is
available, retain that limit and any overdue intended check. A stopped
executor or blocked goal needs its supported continuation path; prose
does not reactivate it. New wake adapters remain separate work with
their own evidence and any applicable authority review.

This first instruction/linkage car is partial. Keep its parent open
until two actual cycles are evidenced: one advancing a completed review
or early-review request, and one refilling a freed native slot. Preserve
native observations, registered admission, copied review/gate receipts
and subsequent source readback. Measure completion-to-next-action delay,
idle slot time while eligible work exists, first useful gate feedback,
repeat gate visits and proof age. Record actual wake capability as a
separate claim. Text checks cannot prove those cycles, unattended wake
or continuous operation.
