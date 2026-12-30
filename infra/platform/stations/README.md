# Platform station bundle — stations as DATA, not migrations

One file per station: `<name>.toml` holds exactly one `[[station]]`
whose `name` is the file name, declaring the fields of `StationSpec`.
The loader refuses `upstream`: a station's walk upstream is its parent
station's page, derived from the tree (backlog a1c0a0ff). It also refuses
the `department` label, retired with the department floor (backlog
aa82eb11). `station-rows-name-served-routes.test.ts`
holds every route a row names to one the router serves. **Adding a station is
dropping a file in.** Changing one is bumping its `version`.

Retiring a declaration field also requires a new version. The live-effect
guard compares the authored row with the system of record before the new
reader runs, so omitting the department label publishes a new version
without it. Previous versions and their audit facts remain intact. The
stored compatibility column is retained for older builds.

Since 2026-09-18 (backlog 393d3234, consolidation H4) this directory
is where a platform station is DECLARED. Before it, seven migrations
were the only home — 116 seeded two rows, 118 and 124 one each, 130 /
133 / 20260910201453 bumped versions, 20260915023614 authored one over
its projection, and 119 / 138 / 139 / 202609101900 UPDATEd columns in
place. Those files stay exactly as they are (migrations are append-only
history); what changed is that `infra/lint/migrations-declare-schema-
only.sh` refuses `INSERT INTO stations` in any migration newer than its
cutover stamp, and `the_stations_bundle_is_the_migrations_pg.rs` holds
this directory equal, column for column, to the active rows those
migrations produce — and proves the seed can rebuild an emptied table
from this directory alone.

**Published by `boss-platform-workflow-seed`**, the same binary and
the same `--seed-path` every launcher already passes: the station
bundle is the `stations` directory beside the Workflow bundle
(`--stations-path` overrides). Insert-if-missing by (name, version),
through `boss_jobs::station_seed::seed_stations`:

| live registry                                   | outcome                 |
|-------------------------------------------------|-------------------------|
| no row of this name                             | insert, active          |
| active row at a LOWER version                   | publish; retire the old |
| row at (name, version) active and EQUAL         | present — untouched     |
| row at (name, version) active and DIFFERENT     | REFUSED, by field       |
| row at (name, version) exists but is not active | superseded — untouched  |
| no row at (name, version); active row is HIGHER | behind — untouched      |

The refusal is the point: a file edited without a version bump would
otherwise disagree silently with every deployment that already has
the row. Live authoring is untouched — an operator's later version
supersedes the file's, and the seed reports it rather than rewriting it.

**A feed limit or a queue order goes live without a car**:
`boss station publish <name> --feed-limit 8 --over v12` (or
`--discipline priority,age`, or `--no-feed-limit`), and
`boss station revert <name> --to v12 --over v13` puts the prior values
back as a new version. `--dry-run` checks and writes nothing. Every other
field still changes by a car, in this directory. One route publishes a
draft, `POST /api/stations/<name>/versions/<v>/publish`, for the draft's own
author. It refuses a draft that moves a protected field of a live row (its
place, who may claim there, and what it holds; the list is
`checked_station_publish_incumbent` in `crates/core/boss-jobs/src/stations.rs`),
judges the station tree inside the write, and refuses a failure the row adds. A new station's first
version goes through it too; a retired station comes back only by a car.
While a station has no feed limit, that route refuses every station that
feeds it. A draft it refuses has spent its version number: the seed reports a
bundle row at that number as superseded and skips it, so the next car takes a
higher one. No limit is too high to publish: the count includes the
station's own line, which no pool or bay bounds.

Parsed by `boss_jobs::seed_loader::load_stations`, which runs every row
through the same viability gate an API publish passes and refuses a
file named for a station it does not hold, a status other than
`active`, and a version below 1. `created_at` is not declared here: it
is stamped by the seed's clock when the row is written.

**`line`** names the Design token a station's card rail draws
(`line = "it"` draws `--map-line-it` in `apps/web/src/styles.css`). The
root and each department — a station directly under it — declare one;
every station below draws the nearest line up its parents, so a child
declares none. A station the company hosts at the root itself is no
department and declares none either: `me`, the person's own station
(design 01fa5bdf step 3, backlog 5cb56bb3), one row for every person
because the session decides whose it is. Its children `my-watchlist`
and `q.platform-admin.task` stood at the root between the executive
desk dissolving (design 2910ec3d car 1, backlog 878fd1e7) and `me`
existing to take them.
`every_top_level_station_names_a_line_the_stylesheet_declares`
(`crates/core/boss-jobs/tests/station_tree.rs`) names that station and
refuses any other top-level row with no line, or one naming a token the
stylesheet does not declare (design c4854fd4, backlog 85cb2103).

**Every station has an admission queue, and a row never declares one**
(R13 of `docs/design/factory-taxonomy-v2.md`, David 2026-11-08 on design
689d1f7f, backlog 72912818). The queue is where a packet whose current
step is addressed to the station waits until the station admits it, and
`GET /api/stations/<name>/queue` answers it for every station
`GET /api/stations` lists. Membership is derived from the record, never
written, and a packet is a member by any one of three paths
(`at_station` in `crates/core/boss-jobs/src/http/stations.rs`, which the
queue and the claim door both ask). First, the row's `predicate` matches
the packet. The other two hold only for a station in the tree. Second,
the packet's current step (its Active step, else its Ready ones) is
addressed inside the station's subtree (`station_queue::addressed_here`).
Third, any Ready or Active step's claim station resolves inside that
subtree. The third path resolves the step against EVERY active tree
row, the way the claim door places it, and only then asks whether the
station it found lies in the subtree, by id (as of 2026-11-26 on
origin/main `e279e348`: `http/stations.rs:1303` hands `list_active()` to
`claim_station` at `:1386`, and `:1388-1396` checks the answer's id
against the subtree). `station_tree::claim_station`
(`station_tree.rs:659`, resolved by `resolve_claim_station` at `:677`)
answers, in order: the step's declared `at` (its recorded one, else its
protocol step's default), which decides alone and is no placement when
it names no active tree row (`:694-704`); else the deepest of all tree
rows, outside the generated `q.`/`a.` names and the per-actor rows,
whose predicate matches the packet on that step or whose subtree that
step is addressed inside, a depth tie going to the first by name
(`:707-731`); else, for a protocol with no `owner`, the single root
(`:733-748`, `root-fallback`). So a deeper row outside the subtree that
holds the step wins, and the packet is then NOT in this station's queue
by the third path. The third path also reads more steps than the second,
so a packet can stand in a station's queue when its predicate does not
match and the current step's declared address lies outside.
**`discipline`** only orders that
queue. It is optional and defaults to `["priority", "age"]`
(`station_queue::default_discipline`, which both this bundle's loader and
`StationSpec` take). A row declares one to reorder its own queue, and
as of 2026-11-26 all 25 rows here declare it: sixteen the default, seven
`["age"]` and two `["recency"]`.
`crates/core/boss-jobs/tests/every_station_answers_its_admission_queue.rs`
pins three things: every listed station answers its queue with its row's
discipline, a row that declares none is loaded with the default
discipline `["priority", "age"]` while a declared one overrides it, and
a name nothing lists is refused 404. That pin checks the discipline a
row carries; it does not queue packets. The order the default produces
(emergency before urgent before standard, older first within each) is
checked by `default_discipline_is_priority_then_age` in
`crates/core/boss-jobs/src/station_queue.rs`.

**Finishing a step sends the packet on** (rule (2) of R13). Completing a
step whose next address is another station is a SEND, and a send is ONE
recorded act that does two things together: the packet joins that
station's admission queue, and the sending station releases EVERY
allocation it granted to the step: its seats, bays and pool draws, not
only the step's own claim. Queuing the packet and releasing part of the
allocation, or releasing it in a later write, does not meet the rule.
The sender sends the packet and gives up its work. It does not track,
wait for or judge what the receiver does, and the receiver admits from
its queue by its discipline when its seats, bays or pools allow. No row
field DECIDES where a packet goes next: the send's address is on the
next step. A row may declare `edges`, its outbound routes by station
name (`StationSpec.edges`, `crates/core/boss-jobs/src/stations.rs:409-421`
on origin/main `e279e348`, as of 2026-11-26), and four rows here do
(`gates.toml:110`, `loading-dock.toml:77`, `repair.toml:55`,
`design-review.toml:63`). The seed and the publish door refuse an edge
naming no active station (`validate_station_edges`, `stations.rs:579`)
and the viability lint a name declared twice (`station_lint.rs:575`),
but the only readers that use it draw the floor
(`apps/web/src/it/tree/station-floor.ts:307`,
`apps/web/src/it/tree/tree-layout.ts:188`); nothing routes a packet by
it. As of 2026-11-26 the rule is decided and the send is NOT
built: no single act both queues the packet and releases everything the
sender granted. A step's own flow-resource claim is released in the
transaction that takes the step out of Active
(`flow_resources::exit_event`), the arrival is the derived membership
above, and each of today's four handoffs sends and releases in its own
way. The taxonomy doc's §Admission queues and sends lists them and who
owns each.

**`placement`** is where a station stands on its PARENT's floor:
`placement = { x = 590, y = 120, w = 230, h = 170 }`, a box in floor
units. Every floor is 1440 x 900 units (`FLOOR_WIDTH` and `FLOOR_HEIGHT`
in `crates/core/boss-jobs/src/stations.rs`), the size of the Plan
artboard David chose the station view on (backlog e3a927c3), and the
view scales it. The placement is optional: a station with none is laid
out on the view's fallback grid. The viability lint refuses an empty box,
a box past the floor's edge, and a box on a row with no parent; the seed
and the live publish door refuse a box that overlaps an active
sibling's (`validate_station_placements`). Moving a station is a new
`placement` and a version bump.

**`feed_limit`** and **`feeds`** say how much work may stand in front of
a constraint (backlog 277df300, design 09bf454d as David amended it on
2026-12-01). The constraint declares `feed_limit`, the most work its feed
may hold at once, and each station whose work enters that feed declares
`feeds = ["<the constraint>"]`. The count is the runs in progress at every
station that feeds it plus the applicable part of its queue depth. For
`gates`, this includes waiting and running car gates and excludes train
and main gates. An owed repair enters the count when its builder run
starts. Change the limit with `boss station publish` (above): it is live in
minutes, with no car. Then bring the constraint's file level: the next car
that edits it takes a version above the live newest and carries every live
value, or it puts the old limit back when it lands. `boss orient` names a
file that is behind its live row; nothing checks that a file which jumps
ahead carries the live values.
Add a feeding station on its own row, by a car. The viability
lint refuses a limit below one or on an `actor` row, a feed named twice,
and either field on a row with no `id`; the seed and the live publish
door refuse a feed naming a station that is not active or declares no
limit, and a station whose feeds lead back to itself
(`validate_station_feeds`). Both are capacity fields, and a tenant's row may
carry neither. Of the capacity fields only `feed_limit` changes by the verb.
`feeds`, `bays`, `capacity`, `allocation`, `host_budgets` and `borrow_limit`
still change only by a car, and the publish route refuses a draft that moves
one on a live row. `GET /api/stations/load` serves
each limited row's `feed` (the count, the limit, the room, and the runs and
the depth it counted, or what could not be read) and `boss orient` prints
it in one line (f8ae2894). An ordinary start has room only below the limit.
An unread part leaves the count and verdict unavailable. Operators apply
this verdict before starting builds or repairs. The claim door enforces
it in the claim transaction (car a73a9817 on 22d20e93). It refuses a new
builder claim at a full or unread feed. Only one urgent new build at a
time passes a full feed, recorded as `feed_pass` on its `building` step
(09bf454d Q3).

**`flow`** names the steps that record what crosses a station, for one
whose own predicate cannot see its crossings afterwards (backlog
11fb5155, design 5704c7dc). `GET /api/stations/flow` counts a station by
the steps its predicate admits, read as the packet stands now; a loading
dock holds a car until boarding writes `train` on it, so every boarded car
was counted nowhere. Such a row declares two marks, `[station.flow.arrived]`
and `[station.flow.departed]`, each a packet `kind` and the `step` of it
whose completion is the crossing. `each` counts one per entry of a list on
the packet (a train's `boarded_jobs`); `closed_outcome_in` drops a closed
packet that ended any other way (a cancelled train's cars came back). The
flow row then says `counted_from`, and reads unavailable, never 0, to a
caller whose scope does not read every packet. The viability lint refuses
a blank mark and marks on a per-actor row; the seed and the live publish
door refuse them on a station with stations in it
(`validate_station_flow_marks`), and the seed refuses a kind, step or
outcome no bundled workflow declares (`validate_flow_mark_steps`).

**`still_bound`** is how long work may stand still at a station before its
floor draws it past its bound (backlog f54fa212):
`still_bound = { waiting_hours = 72, held_hours = 8, quiet_hours = 24 }`,
for a packet waiting, a claim held, and the station itself quiet while it
holds work. Each key is optional. One a row does not declare is the
nearest station's up its parents, and where none declares it the floor
uses its own default and its legend says so. It colours a floor and moves
nothing, so it is not a capacity field and no row need declare it. The
viability lint refuses a bound under an hour or over a year (8760 hours),
a declaration that names none, and one on a row with no `id`.

**`empty_recheck_minutes`** is how long a pull that finds the station
empty waits before its puller asks again (design ecc45bb1 Q1, item
2ae53ee2): `empty_recheck_minutes = 5`. A station that declares it stores
the pull's Empty receipt under its request, with `check_at` that many
minutes after the pull was judged, beside one `jobs.station.pull_empty`
fact, and still answers 204; the pool runner settles the pull on that
receipt and holds until `check_at`. A station that declares none stores
nothing for an empty pull and answers 204 alone, so no recheck time is
ever one the store made up. The viability lint refuses 0, which would
re-pull at once. `build` declares it (build.toml v9). The same number also
sets when the pool runner asks again after the station refused its pull a
resource: that many minutes after the refusal was judged (design cccd9440
D1, item 6175feff), so tuning it for empty pulls moves both.

**`gate_move_after_minutes`** is how long an accepted gate request may wait
on a host with no free bay before it may move, once, to a host that has one
(design ba7d80d1, backlog 7fe00359). A row that declares none moves nothing.
`gates` declares 10; the measurement behind it is in `gates.toml`. The
resident pass makes the move (`gate/reservation/host_move.rs` in
`boss-cli`), one at a time, and the request's run, car, hold and park intent
go with it. A request that a testing frame waits on stays where it is. The
viability lint refuses 0, more than a day (1440), and a row that is not
`equipment`. It is protected: exact publication of a draft may not change
it, so a declaration ships as this directory's row.
