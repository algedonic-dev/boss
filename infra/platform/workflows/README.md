# Platform Workflow bundle — protocols as DATA, not Rust literals

One file per protocol: `<kind>.toml` holds exactly one `[[workflow]]`
whose `kind` is the file name. **Adding a protocol is dropping a file
in.** Nothing is appended anywhere; two cars adding kinds touch no
shared line. Pin a kind's decided shape in its own test file,
`crates/core/boss-jobs/tests/platform_bundle_<kind>.rs`, for the same
reason.

This directory was one file (`workflows.toml`) until 2026-09-08, when
two protocol cars parked in one day and the second was left behind on
the tail conflict — the exact shape CLAUDE.md §9a records for
`manifest.txt`, and collapsed the same way `infra/postgres/schema/`
was: the listing is the definition, every reader derives it
independently (`seed_loader::load_workflows` reads the directory in
file-name order; `timers-leave-a-packet.sh` greps `*.toml`; `boss
workflow publish <kind> infra/platform/workflows` or
`.../<kind>.toml` names the same row). Load order carries no meaning:
the seed is insert-if-missing per kind and the viability lint is
per-spec. The loader refuses a file named for a kind it does not
hold, a file holding two, and an empty directory.

David, 2026-08-15: "get those protocols prioritized to be fully moved
into data and registry configurations. That is hunting leakage between
the layers too" — CLAUDE.md's own test: "a protocol that cannot be
replaced without a deploy has leaked into the substrate".

Three of the four registries carrying the operating model now seed as
data the same way this one does: dispatcher_rules from
`infra/dispatcher/rules/` (2026-09-11), stations from `../stations/`
and step_plugins from `../step-plugins/` (both 2026-09-18, backlog
393d3234 — until that day each of those two was declared only by
migration inserts, which is a seed nothing can re-run or drift-check;
the JS under `infra/step-plugins/` was data, the row naming it was
not). `workflows` was the last out: its kinds were Rust literals in
`platform_workflows()`, and an API publish of one is REVERTED on the
next boot because bootstrap_reconcile republishes the code default
(68331085).

**`platform_workflows()` is EMPTY as of 2026-09-11**, so this directory
is the whole platform protocol set. The last four out were
`design-doc-review` and the three `maintenance_spec` chores (backup,
audit-integrity, ledger-replay), and the roster is now pinned empty
from two sides: `platform_workflows_carries_the_shipped_meta_kinds` in
registry.rs, and the lint below, which requires the function body to
read exactly `vec![]`.

A kind that leaves the roster for this directory does NOT change the
row a live deployment already has. `bootstrap_reconcile` only iterates
the roster, so the kind simply stops being reconciled; the seed is
insert-if-missing and an active row is present, so it is untouched. The
four rows kept their versions — `design-doc-review` v1, the three
chores v3 — no version was retired, and no in-flight packet's pin
moved. What changes is ownership: nothing rewrites those rows any more,
so an operator's edit survives a pod roll, and a correction the tree
makes no longer reaches the row on its own. `design-doc-review` is the
worked case: its live v1 `description` still names a surface deleted on
2026-09-10, because reconcile's drift test excludes `description` as
cosmetic, and the file here carries the corrected text. Publishing a
new version from a bundle file is `boss workflow publish <kind>`.

Parsed by `boss_jobs::seed_loader::load_workflows`, the same reader the
brewery's 25-row bundle uses. Authored rather than generated on
purpose: `WorkflowSpec` does NOT serialize to TOML — TOML has no null,
so every `None` field fails with UnsupportedType(unit). The fidelity
guarantee therefore runs the other way, and it is not optional:
`the_platform_bundle_matches_the_specs_it_replaced` (registry.rs)
parses this directory and asserts each converted row equals the spec
it replaces, field for field; `platform_bundle.rs` runs the viability
lint over every file and pins the one-kind-per-file rule.

That test is David's answer to protocols-as-data Q4 made mechanical:
"moving user-feedback v10 from code to bundle must produce a row
identical to the live v10 — not v11. If the loader publishes a new
version instead of recognising the existing one, every in-flight
packet keeps its old spec and the board grows a second lineage."

Seeding is insert-if-missing (`boss-platform-workflow-seed`): a fresh
database gets every kind here at v1; a live one keeps whatever it has,
and a new version goes live through `boss workflow publish`, which
reads the same file — one definition.

## A kind the registry admits and this directory does not is a defect

`infra/lint/the-live-protocols-are-the-authored-protocols.sh` compares
the live registry to this tree and FAILS naming any admitted kind the
tree does not author — the direct analogue of
`the-live-rules-are-the-authored-rules.sh` one registry down. Measured
2026-09-10: 84 admitted kinds, twelve of them with no authored source
anywhere — `gate-run` (the protocol every car's gate packet runs on),
`publish-request` (how a credential-less workspace reaches the forge),
`maintenance-sweep` (the chore family seven clock rules spawn),
`approval`, `doc-flatten`, `incident`, `join-a-node`, `learning`,
`park-a-job`, `protocol-retro`, and the brewery's `keg-return` and
`tasting-panel`. All twelve were backfilled in the same change that
added the lint, so it landed with an EMPTY exemption list and stays
that way: publishing a new version live is still legal, leaving the
tree unable to describe it is not.

The lint counts four authoring homes, because the question it asks is
"can a reader find out what this protocol is": this directory, a
tenant's `examples/<tenant>/seeds/workflows.toml`, a Rust literal in
`platform_workflows()`, and an insert in `infra/postgres/schema/`
(how `repair-a-train` arrived). The last two are duplication this tree
is moving away from, not endorsements — and since 2026-09-11 the lint
says so about the third directly: a kind in `platform_workflows()` is a
FAILURE on its own, not merely a tolerated home, because a protocol
there cannot be changed without shipping a binary. The reverse
direction — a file with no live row — is REPORTED, never failed on: it
is the window between a protocol car's merge and the converge behind
it, and the permanent state of whichever tenant a deployment does not
run.

## A live row that no longer says what its file says is a defect too

The check above is satisfied by a file that exists and is WRONG, and one
was: `design-doc-review`'s live v1 `description` named `boss-docs-api`,
`/api/design/pending-decisions` and the flush jobs — all deleted on
2026-09-10 — while the file here carried the corrected text (backlog
e882b74c). Two mechanisms each declined to close it: the seed is
insert-if-missing, so a present row is skipped whole, and
`bootstrap_reconcile`'s `kind_body_matches` excludes `description` as
cosmetic. The same lint now compares **`description`, `label` and
`category`** — the scalar strings an operator reads — between each file
here and the live ACTIVE row for that kind, and names every
disagreement with the kind, the field, the live version and an excerpt
either side of the first differing character.

`owning_team` is deliberately NOT compared: the loader overrides the
file's key (`spec.owning_team = default_owner`), so a disagreement there
is a file claiming something no publish could ever make true.

Every other key is compared as well, since 2026-09-28: the step facets
(count, titles, required and optional fields, labels, agent blocks),
every other step key (`ready_when`, `kind`, `metadata_defaults`, …) and
every other workflow key (`metadata`, `subject_kinds`,
`metadata_schema`, `entitlements`). Structural keys were out on the
argument that they need the publish path's normalisation first;
measured over all 56 live kinds, only a step's `authority_role` did (the
publish fills it from the owner role, so it is compared only when the
file names one), and leaving the rest out hid two files whose revisions
the registry never took — `incident`'s surface and `publish-request`'s
owner role (backlog 462cdfe3). A file declares no version, so a finding
names the LIVE version it was measured against.

A drift is **REPORTED, never failed on** under a bare invocation, for
the same reason the existence check tolerates its own direction: a car
edits a description, merges, and the row does not move until an operator
runs `boss workflow publish <kind> infra/platform/workflows/<kind>.toml`.
Redding every car in between would be the churn argument that excluded
the field from reconcile, arriving again as a red gate. Run the lint
with `--require-live` to get a verdict instead: drift exits 2, and an
unreachable registry exits **75** rather than skipping to 0, because a
check that passes when it could not read is worse than no check. The
comparison also refuses (exit 1) rather than report a vacuous clean
bill if it compared fewer than 20 kinds — an empty bundle, a broken
reader, or a registry answering about a different world all find no
drift, which reads exactly like agreement.

**Render a backfill from the live row; do not retype it.** A file that
disagrees with the live row replaces one problem with a worse one. Four
columns have no TOML key and so cannot round-trip — `version`,
`status`, `created_at` and `owning_team`. The first three are correct
to omit: the seed is insert-if-missing, so a fresh database publishes
this body as its own v1 while a live lineage keeps the version it
reached. `owning_team` is written in the files that have one only to
record the live value; the loader stamps the bundle's default and
ignores the key.

## Every protocol names its owner station

Each row's `metadata.owner` is the stable `id` of the standing station
that owns the protocol (docs/design/station-tree.md §2 and §4; T6 of
design 4b27a65a, backlog baac0b65): the company's root, `engineering`,
`operations` or `finance` today, as design c0ae096f §1 decided on
2026-11-10 (twelve rows moved from the first assignment in car 2's
first sweep; held `publish-a-protocol` moves at the platform owner's
own publish). Three of the twelve, `break-glass-enrolment`,
`enroll-a-managed-agent` and `workflow-design`, are passkey-protected
on the server, so each carries a file under
`infra/platform/workflow-holds/` and goes live at the owner's signed
publish; the other nine an agent publishes (review 6254feec). It names
an id, never a name or an
address, so re-parenting or renaming a station moves no protocol, and
moving a protocol is changing this one value (§8 rule 3).
`station_tree::validate_protocol_owners` judges it, and
`crates/core/boss-jobs/tests/station_tree.rs` pins every row. The steps
a protocol places are checked against its owner's subtree (next
section; docs/invariants/a-protocol-names-only-its-owners-subtree.toml).
`metadata.department` stays beside it until the department join reads
the owner: `boss_jobs::department::kinds_declaring`, behind
`GET /api/jobs?department=<code>`, which the department pages
(`apps/web/src/departments/department.ts`) read — and `it` is still a
live department there until its retirement (design df0ecd8b).

## A step stands at a station, or hands off

A step names WHERE it runs as `metadata_defaults.at`, the stable `id`
of a station inside its protocol's owner's subtree, or names a
hand-off as `metadata_defaults.fulfilled_by`, the kind of the protocol
that fulfils it under that kind's own owner; never both
(docs/design/station-tree.md §1 and §4; T6, backlog baac0b65).
`station_tree::validate_protocol_subtree` judges every row and the
station-tree pins hold the bundle to it, so moving a protocol to
another owner names every step that would fall outside its new subtree
(§8 rule 3). A live publish is held to the same: every publish door, the
editor's dry run and `boss tenant check` refuse a step whose `at` names
no active station or one outside the row's owner's subtree, naming the
step (`workflow_lint::gate_active_at`). Only the bundle's check judges
that a `fulfilled_by` names a protocol that exists, because a door holds
one row and not the registry. `at` is placement only: who may claim the
step is still its `audience` and `executor`.

Engineering's protocols place every work step (sweep 2 of design
c0ae096f, backlog baac0b65): a robot's work at `build`, a car's
`review` step (held for its review, or riding its train) at
engineering's `review` stage, a boarding train at `loading-dock`, a
train's PR and merge on the `forge` and its CI at `forge-ci`, a landed
car's two debts at `probe-shed` and `landed-review`, a design's
questions at `design-review` and its fold at `design`. Sweep 3 puts a
protocol's experiment and its weekly retro at `design` as well, robot
steps included, because that stage is where protocols are worked on;
`build` holds the robot work that ships a car. `workflow-design`'s
author, validate, approve and publish stand there too (backlog
baac0b65, 2026-12-13); that row is held, so the placement goes live
at the platform owner's signed publish. A step that
waits on another packet hands off to it: a car's `gate` and a run's
`verdict` are `fulfilled_by = "gate-run"`. An `at` never names a
station whose own predicate refuses the packets standing at that step:
a queue is its predicate OR its tree address, so the car's `review`
placed at `loading-dock` would add held and train-borne cars to the
dock queue the dock's predicate keeps them out of; a boardable car
still stands at the dock through that predicate. The pin does not
require a marker (a trigger, an outcome) to name a station. The steps with
no honest station are named, each with its reason, in
`ENGINEERING_UNPLACED` in `crates/core/boss-jobs/tests/station_tree.rs`,
and `every_engineering_work_step_names_where_it_runs_or_why_not` refuses
a new engineering step that is neither.

A protocol engineering's `admission` station owns stands at admission,
its own station (design 4c92860f q4, 2026-12-10): every work step of
`marshal-a-car`, the frame admission admits with, names `at` =
admission. `every_work_step_of_an_admission_protocol_stands_at_admission`
reads the owner rather than a list, so a protocol admission comes to own
is held to the same. Its first five steps are the duties of the staged
default, `station-protocols/default-station-admission.toml`, which a
station's own protocol extends (design 187ab077 D1); an edit to a duty is
made in both files, and
`the_five_duties_are_the_defaults_own_steps_before_the_stations` names
one that drifts.

A protocol the `gates` station owns is the other way about once the test
begins. `test-a-change`, the frame gates admits with, opens with the same
five default duties, which stand at gates
(`the_five_duties_are_the_defaults_own_steps_before_the_test` holds them
to the default). From `test` on the work is done by the gate-run that
tests the change, and that packet already holds the bay, so every such
step is `fulfilled_by = "gate-run"` and none names `at`: placed there,
the change would stand in the gates queue beside its own gate.
`a_change_under_test_is_not_a_second_packet_in_the_gates_queue` holds
each step to it. A change the intake returns starts no gate: the step
whose `intake_return` names the intake's reason is completed with it by
the station, and the frame leaves `turned-away` (design 79a93644).

A step of a station's own protocol, the frame a station admits with, may
wait on two facts more than a packet's own steps can (backlog 4d416279).
`job.returned.station` (an id) and `job.returned.outcome` are the last
station to return into that frame, or the return its parent routed there.
`job.unheld` is true while no open step of the packet carries a `hold` or
an operator's stop. A car that was held for a review, or whose protocol has
a Release step, also needs a release recorded at its gated head: clearing
the hold is not a release (backlog 9d7a6b57).
All are absent, so false, in a packet's own protocol.
A terminal that a parent's `return` route completes names the return it
waits for: `outcome` markers are completed as soon as they are ready, so
one that names only the parent's own steps would return the parent while
its child still stands.

A duty of a station's admission protocol can be answered from the
packet's own record, so a change that visits several stations is not
judged afresh at each (backlog 4d416279). Its row says what may be
carried, in `metadata_defaults`:
`answered_on_record = { judged_at, passes, while_same }`. `judged_at` is
`any-station` for a question that reads the same wherever it is asked,
and `this-station` for one about the station, which only its own earlier
answer serves. `passes` lists the words of `disposition` that let the
packet on. `while_same` lists JSON pointers into the packet (`/title`,
`/metadata/branch`); the answer stands while each reads as it did when
the judging frame was admitted. The jobs service copies the newest
judgement and signs the step `automation:jobs`; under the same key the
step then names the station, frame and step it came from, who decided and
when. Anything else leaves the duty for a judge: no earlier answer, a
word that did not pass, a corrected step, a packet that changed, or an
earlier duty of this frame that now says otherwise. An answer carries only
from a frame whose own protocol declared the same pointers, because that
frame's admission is what recorded them. Four rows declare it, with one
list of pointers: `make-a-change`, `test-a-change`, `develop-a-change` and
`load-a-change`, the frames of engineering, gates, development and the
loading dock (`the_line_asks_the_defaults_duties_once` holds them equal).
Development's `consider-bundle` names one more, the gate receipt it judges
a red by, so each new verdict asks it again.
Gates and the dock take any station's word that a change stands alone, and
judge a bundle themselves. No row carries `record-return`: each station
admits for itself.

A duty's row can also state the answer, where the frame's own record leaves
only one: `answered_when = [{ when, answer }]` in `metadata_defaults`. The
first `when` that holds is recorded with its `answer`, signed
`automation:jobs`, and under the same key the step then names the predicate
that held. `when` is written as a `ready_when` is, over the steps of this
protocol, `job.returned` and `job.unheld`. It may not read `job.metadata`,
which the packet's filer writes. It is no judgement: the step says
`judged = false` beside the predicate, and no other frame carries it. State
an answer only where the fact leaves no other. Where the procedure asks for
a second fact, or the fact is absent, the duty waits for a judge. The same
four rows declare it for a packet whose kind declares no tags and for an
intake every duty passed; Development's also for a change its gate judged,
and for a green one that needs no other. A `bundle` leaves the admission to
a judge at every station, whatever an earlier one admitted, for such a change
may have to become one car first. The dock's row
does not say that a change belongs there: a held one may have reached main
another way. A clean
change is then judged five times on its way to a train
(`a_first_green_is_judged_five_times_and_not_twenty`). What stopped a change
is still a judge's to write. A frame keeps the version it was admitted
under, so one that already stood is judged as before.
Engineering's frame stands while the change goes round the other three on
Engineering's routes. No route is live, so none of them admits a packet.

Operations places a step an automation runs where that automation is
provisioned (the first operations sweep of design c0ae096f, backlog
baac0b65): a step whose `audience` names an automation row stands at
the row's `station`, so every chore's `run` step, run by
`automation:boss-step` or `automation:dev-scratch-reclaim`, stands at
`estate`. Nothing lists the chores:
`every_operations_step_an_automaton_runs_stands_at_its_host_station`
reads both rows and names a new chore's `run` step that is not placed,
and names, each with its reason, the steps whose automation stands
outside operations' subtree.

The steps of operations' protocols that a person or an agent works are
held the way engineering's are (the second operations sweep, backlog
baac0b65): `every_operations_work_step_names_where_it_runs_or_why_not`
refuses an operations work step that names no station unless its
protocol is in `OPERATIONS_UNPLACED` with its reason, and it re-checks
that reason: a held kind still carries its file under
`infra/platform/workflow-holds/`, and a row named for a signed publish
is still one the server protects. The three protocols that keep a box
by hand, `join-a-node`, `replace-a-disk` and
`node-maintenance-window`, stand at `estate`, the hosts observed and
kept. Design 4c92860f (2026-12-10) put eight more there, because each
observes or acts on the hosts: `capacity-review`,
`dns-zone-observation`, `factory-seat-alarm`,
`inspect-a-github-installation`, `maintenance-sweep`,
`regenerate-deployment`, `roll-the-dev-pod` and
`runtime-roster-capture` (the third operations sweep).
`incident` stands at `operations` itself, and finance's two ledger
`run` steps, which `automation:boss-step` runs from `estate`, name no
station and are listed with their reason in
`FINANCE_AUTOMATA_HOSTED_ELSEWHERE` (design e7da3143).
