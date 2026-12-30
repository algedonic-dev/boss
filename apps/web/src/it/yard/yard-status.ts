// The yard status read-model client — "what is the yard doing, and
// why?" from one server-computed payload (phase 0 of "Three planes: the
// cluster is the system", docs/architecture-decisions.md). The backend (`GET /api/yard/status`) does the aggregation:
// it reads the pr-train Jobs, the dock, the LIVE cadence rows and the
// delivery policy, and surfaces the block reason a stuck train used to
// bury in step metadata. This module deserializes that payload ONCE and
// exposes pure derive helpers for rendering.
//
// Contrast with `yard.ts` (the departure board): that page composes
// several endpoints client-side and watches trains move. This one asks
// the narrower operational question — where is each train, and if it is
// stuck, why — and gets the answer, block reason and boarding predicate
// included, computed server-side from the system of record.

import { fetchRemote, type Remote } from '../../data/remote';
import { NOT_IN_SCOPE } from '../../policy/withheld';
import { CANCEL_ROLE, DELIVERY_CHANNELS, type DeliveryChannel } from './yard';

// ---------------------------------------------------------------------
// Wire types — the shape of GET /api/yard/status. Parsed once, below.
// ---------------------------------------------------------------------

export type TrainPhase =
  | 'boarding'
  | 'awaiting-ci'
  | 'awaiting-merge'
  | 'deploying'
  | 'converging'
  | 'arrived';

/** Why a train is not moving — the fact the conductor wrote down
 *  somewhere an operator had no reason to look. A discriminated union
 *  on `kind`, mirroring the Rust `TrainBlock`. */
export type TrainBlock =
  | { readonly kind: 'deploy-blocked'; readonly reason: string; readonly since: string | null }
  | { readonly kind: 'ci-red'; readonly checks: string | null }
  | { readonly kind: 'converge-overdue' }
  | { readonly kind: 'stalled'; readonly since: string }
  | { readonly kind: 'pre-pr-stalled'; readonly since: string };

/** When a train in flight is expected to arrive — or why that cannot
 *  be said. A discriminated union on `kind`, mirroring the Rust
 *  `TrainEta`: a reader gets either a figure or a reason, never a bare
 *  null to interpret.
 *
 *  MEASURED 2026-09-10 over the live record: the two legs are the same
 *  size (board→merge median 1,206s, merge→arrival 1,183s), so a merged
 *  train told the whole-journey figure is told roughly double what it
 *  has left. That is why `leg` is on the wire. */
export type TrainEta =
  | Readonly<{
      kind: 'estimate';
      /** Which leg the figure covers: `boarding → arrival` before the
       *  merge, `merge → arrival` after it. */
      leg: string;
      remaining_seconds: number;
      /** The 10th and 90th percentiles of the same population — the
       *  spread, published because one number would over-claim. */
      remaining_low_seconds: number;
      remaining_high_seconds: number;
      sample_size: number;
      basis: string;
      /** Elapsed has passed the 90th percentile of everything measured. */
      overdue: boolean;
    }>
  | Readonly<{ kind: 'unknown'; reason: string }>;

export type TrainStatus = Readonly<{
  id: string;
  title: string;
  phase: TrainPhase;
  at_step: string | null;
  block: TrainBlock | null;
  ci_result: string | null;
  pr_url: string | null;
  car_count: number;
  /** How this train ships — the heaviest of its cars' channels, stamped
   *  by the conductor at board (`metadata.delivery_channel`, cffef553).
   *  Named on the card: 'data train · 1 car'. Null for a train boarded
   *  before the stamp existed, or a server that does not send it —
   *  drawn as nothing, never guessed: unlike a car, an old train has no
   *  default worth asserting. */
  channel: DeliveryChannel | null;
  /** When the train boarded (RFC3339, the collect step's stamp). Null
   *  on a server that does not send it; the floor then reads the
   *  boarding minute off the title. */
  boarded_at: string | null;
  /** When this train is expected to arrive, or why that cannot be said.
   *  A server that does not send one reads as `unknown` with a reason —
   *  the page never shows a fabricated zero. */
  eta: TrainEta;
}>;

export type DockCar = Readonly<{
  id: string;
  title: string;
  branch: string | null;
  parked_since: string;
  /** How many red trains have released this car — the conductor's
   *  stamp, as the server states it. Absent on an older server, and
   *  ONLY then: a stated 0 is "clean", not "unknown", so a reader falls
   *  back to its own count only when the field is missing (ac80357b). */
  red_trains?: number;
}>;

type DockReleaseRow = DockCar & Readonly<{ reasons: readonly string[] }>;

/** A car standing ON the dock that cannot board: an operator wrote a
 *  `hold` on its review step — a car whose branch is correct but whose
 *  world is not (a node cordoned under it, an object to delete first, a
 *  companion car it must land with).
 *
 *  A SIBLING of `HeldGreen`, not a member of its lane. Both answer "what
 *  cannot move" and they are different answers: a held green has no car
 *  and is released by filing one; a held car is on the dock and is
 *  released by clearing the marker. Their fields would also collide —
 *  `HeldGreen.packet_id` is a gate-run and its `since` is when that run
 *  opened, while a held car's packet is the ship-a-change and its stamp
 *  is when the car parked. The Rust `HeldCar` flattens a `DockCar`, so
 *  this is a dock row plus its reason, field for field. */
export type HeldCar = Readonly<{
  id: string;
  title: string;
  branch: string | null;
  parked_since: string;
  /** The dock row's strike count — see `DockCar.red_trains`. This is
   *  the row the held lane is drawn from once the dock station stops
   *  listing a held car, so the count must ride HERE or nowhere. */
  red_trains?: number;
  /** Why it cannot board. A bare `hold: true` reads "no reason
   *  recorded" — the same words the held-green lane uses. */
  reason: string;
  /** What the car is owed next, read by the server from its heads and
   *  verdicts. Absent when a fact is missing or the server is older. */
  owed?: HeldCarOwed;
  /** What a release of this car rests on, and the release door's own
   *  answer, asked when the status was read (backlog ed8e5c85). `null`
   *  when the server stated none: a red re-gate, a car this viewer
   *  cannot read, or an older server. Optional so the rows other lenses
   *  build (the floor's fixtures) need not invent one. */
  release?: ReleaseDecision | null;
  /** The release rule's own record of why it LEFT this car held — the
   *  door's refusal, as the door said it (`boss_jobs::yard::AutoRelease`,
   *  backlog 60993cda). A held car the rule tried and failed to release
   *  must not look like one nobody tried. `null` when the rule never
   *  refused it, or on an older server. */
  auto_release?: AutoRelease | null;
  /** The carrier car this car is FOLDED into (`boss_jobs::yard::
   *  car_folded_into`, design 2f75d67d Q1): it lands when that car lands
   *  and no Release lifts it. Absent for every other car and on an older
   *  server. */
  folded_into?: string | null;
  /** How that carrier was SPENT without landing ('closed, outcome
   *  'abandoned''; `boss_jobs::car_fold::carrier_spent`, design 2f75d67d
   *  D2): the car will not land with it. Absent for a carrier in flight
   *  or landed, one this viewer cannot read, and on an older server. */
  carrier_spent?: string | null;
  /** The car this car's work already LANDED in (`boss_jobs::yard::
   *  LandedIn`, backlog 36845335). Such a car is closed, never released;
   *  `refusal` is why the close door would refuse this viewer. Absent for
   *  every other car and on an older server. */
  landed_in?: Readonly<{ carrier: string; refusal: string | null }> | null;
}>;

/** The sentence a folded held car's row says (design 2f75d67d Q1,
 *  backlog 6e6ab9ac), or null for a car that is not folded. The review
 *  cell already prints the release door's fold refusal, but the server
 *  computes that decision only for an operator-held car the viewer can
 *  read; this line rides the row's own `folded_into` field and so does
 *  not depend on that per-car read. A car held
 *  before it was folded keeps its own reason ('waiting on a node'), so the
 *  line names the carrier; a car the fold found unheld already carries the
 *  fold's own reason ('folded into car X (branch) — it lands when that car
 *  lands', car_fold.rs), so the line adds only what that reason does not
 *  say (review b639b5cf F2). The road back is the fold door's undo.
 *
 *  The structured `folded_into` is the truth, never the prose: the fold
 *  door KEEPS a hold reason that was already there, so a preserved note
 *  can begin 'folded into ' and name no car, or name an earlier carrier.
 *  Only the fold door's own sentence for THIS carrier lets the line skip
 *  the carrier (review 1fd1b257 F1) — the WHOLE sentence, not its
 *  opening: a preserved note may open 'folded into car <this carrier>'
 *  and go on to deny the fold, and the row must still state the landing
 *  dependency from the structured field (review e1460c8d F1). */
export function heldCarFold(car: HeldCar): string | null {
  const into = car.folded_into?.trim();
  if (!into) return null;
  const carrier = into.slice(0, 8);
  // The undo names the folded packet's UUID, never its branch: a legal
  // Git branch such as feat/example(v2) is not a bare shell word, so the
  // copied line broke the shell before the door could read it, while the
  // door resolves a UUID just the same (rerail::select_car; review
  // e0b47ac9 F1).
  const rest = `no Release lifts it; the road back is \`boss car fold ${car.id} --undo --why <reason>\``;
  // A SPENT carrier (design 2f75d67d D2): the fold door's own reason still
  // says 'it lands when that car lands', which is now false, so this line
  // names the carrier and contradicts it whatever the reason says.
  const spent = car.carrier_spent?.trim();
  if (spent) {
    return `folded into car ${carrier}, which was spent without landing (${spent}) — this car will not land with it; ${rest}`;
  }
  return isFoldReasonFor(car.reason, carrier)
    ? rest
    : `folded into car ${carrier} — it lands when that car lands, and ${rest}`;
}

/** What a held car's REASON cell says: the stored hold reason, then the
 *  fold line (null for a car that is not folded). Review 0ff9804f F1: a
 *  car the fold door found unheld carries the door's own reason, 'it
 *  lands when that car lands', and the panel printed it above the fold
 *  line, so a SPENT carrier drew that promise beside 'this car will not
 *  land with it'. When the carrier is spent and the reason is exactly the
 *  fold door's sentence for it (isFoldReasonFor, never a looser match),
 *  the cell drops that sentence and the orphaned-carrier line stands in
 *  its place. An operator's own reason stays, and the row's stored
 *  reason is not touched: this is a view of the record, never a write. */
export function heldCarReasonCell(car: HeldCar): Readonly<{ reason: string | null; fold: string | null }> {
  const fold = heldCarFold(car);
  const into = car.folded_into?.trim();
  const spent = car.carrier_spent?.trim();
  const superseded = !!into && !!spent && isFoldReasonFor(car.reason, into.slice(0, 8));
  return { reason: superseded ? null : car.reason, fold };
}

/** Is the hold reason exactly the one the fold door writes for this
 *  carrier: 'folded into car <short id> (<branch or id>) — it lands when
 *  that car lands' (car_fold.rs, fold_writes)? Nothing may precede,
 *  follow or interrupt it, so a note that only borrows its opening, or
 *  names a car whose id merely begins with the same characters, is not
 *  read as stating the dependency. `shortId` is the carrier's FIRST EIGHT
 *  characters and nothing else: the door writes only short(carrier), so a
 *  note spelling the full UUID was never the door's, and accepting it hid
 *  a person's note kept beside a spent carrier (review 0c449202 F1).
 *
 *  The target is the carrier's branch printed VERBATIM, and the row
 *  carries no structured record of which door wrote the hold or of the
 *  carrier's branch, so the target is judged by the rule Git itself
 *  applies to it: any name `git check-ref-format` accepts is the door's
 *  sentence. Refusing parentheses kept the door's promise in the cell for
 *  a spent carrier on feat/carrier(v2), a legal branch (review 6537c8a9
 *  F1). A target no branch can be — whitespace, `..` — is a person's. */
function isFoldReasonFor(reason: string, shortId: string): boolean {
  const head = `folded into car ${shortId} (`;
  const tail = ') — it lands when that car lands';
  if (!reason.startsWith(head) || !reason.endsWith(tail)) return false;
  return isGitBranchName(reason.slice(head.length, reason.length - tail.length));
}

/** Git's own rules for a branch name, as `git check-ref-format --branch`
 *  applies them (git-check-ref-format(1)): no control character, space or
 *  any of ~ ^ : ? * [ \, no `..`, no `@{`, no empty component or one
 *  beginning with `.` or ending in `.lock`, no trailing `.`, and --branch
 *  also refuses `HEAD` and a leading `-`. Parentheses are legal, and so is
 *  `@` alone: the rule against a bare `@` is about the whole ref, and
 *  refs/heads/@ is not one (review c75b2bff F1; every verdict in the test
 *  measured with git 2.39.5). */
function isGitBranchName(name: string): boolean {
  if (name === '' || name === 'HEAD' || name.startsWith('-') || name.endsWith('.')) return false;
  if (/[\x00-\x20\x7f~^:?*[\\]/.test(name) || name.includes('..') || name.includes('@{')) return false;
  return name.split('/').every((part) => part !== '' && !part.startsWith('.') && !part.endsWith('.lock'));
}

/** `boss_jobs::yard::HeldCarOwed`: what a held car is owed next, read
 *  from its heads and verdicts (backlog 8493ca22). The labels are listed
 *  in the server's counting order. */
type HeldCarOwed = 'repair' | 're-review' | 'first-review' | 'release' | 'reserved';

const heldCarOwedLabels: Record<HeldCarOwed, string> = {
  repair: 'awaiting repair',
  're-review': 'awaiting re-review',
  'first-review': 'awaiting a first review',
  release: 'awaiting release',
  reserved: 'reserved for a named releaser',
};

function isHeldCarOwed(value: unknown): value is HeldCarOwed {
  return typeof value === 'string' && Object.hasOwn(heldCarOwedLabels, value);
}

export function heldCarOwed(car: HeldCar): string | null {
  return car.owed ? heldCarOwedLabels[car.owed] : null;
}

export function heldCarOwedSummary(cars: readonly HeldCar[]): string {
  return Object.entries(heldCarOwedLabels)
    .map(([kind, label]) => {
      const count = cars.filter(car => car.owed === kind).length;
      return count > 0 ? `${count} ${label}` : '';
    })
    .filter(Boolean)
    .join(', ');
}

/** `boss_jobs::yard::AutoRelease`: the rule that releases a held car on
 *  its reviewer's verdict, saying why it did not. */
export type AutoRelease = Readonly<{
  /** The reviewer's run the rule asked about. */
  review: string | null;
  outcome: string | null;
  why: string;
  /** The rule, as `automation:rule:<name>`. */
  by: string | null;
  at: string | null;
}>;

/** `boss_jobs::car_release::Decision`, as the server states it. Nothing
 *  here is judged: `releasable` and `refusal` come from the same rule
 *  `POST /api/jobs/{car}/release` applies, so the row cannot offer a
 *  release the door refuses. */
export type ReleaseDecision = Readonly<{
  /** The reviewer's agent-run the release would name. */
  review: string | null;
  verdict: string | null;
  /** The head that review read. */
  reviewed_sha: string | null;
  /** The head the hold was placed at. */
  head: string | null;
  head_matches: boolean | null;
  /** The reviewer's own "SAFE TO RELEASE WITHOUT DAVID: …" line. */
  safe_line: string | null;
  /** The model the review declared and the one its report observed. */
  model: string | null;
  model_differs: boolean;
  releasable: boolean;
  refusal: string | null;
}>;

/** Whether the server could READ one of the boarding block's inputs, as
 *  it states it on the wire. `null` on a server that does not state it —
 *  the page then reads the fields it qualifies exactly as it always did.
 *
 *  It exists because the nulls it qualifies cannot carry the distinction
 *  themselves: `dock_threshold: null` is "no depth rule is configured" on
 *  a registry that was read and "I could not tell you" on one that was
 *  not, and those ask an operator for different things (31783deb).
 *  `dock_depth` can express its own unread state as a null against a
 *  number; a field whose null is ALREADY a legitimate value cannot.
 *
 *  `withheld` (backlog d0058c92 on the server, bd506215 here): the read
 *  was not MADE for this caller, whose policy scope does not read every
 *  packet. The value beside it carries no information, as with `unread`,
 *  but it is a refusal and is drawn as one — neutral, never trouble. */
export type ReadState = 'read' | 'unread' | 'withheld';

export type BoardingPredicate = Readonly<{
  dock_threshold: number | null;
  cooldown_minutes: number | null;
  at_times: readonly string[];
  /** Whether the server read the cadence rows. `unread` says the three
   *  fields above are unknowns, not absences — and the server's own
   *  `summary` then says so in words. */
  cadence_reading: ReadState | null;
  /** How many cars are parked right now, or NULL when the server could
   *  not read the dock — the `loading-dock` station row did not serve.
   *  Never coerced to 0: a zero is a count, and a count nobody took is
   *  the shape that passes an absence check falsely (61085a9e measured
   *  exactly that on this endpoint, and efe6ef10 is the server's own
   *  version of it). Everything below that reads a depth must branch on
   *  the null rather than fall through to "below the threshold". */
  dock_depth: number | null;
  /** Whether the threshold is met — null when the question has NO
   *  ANSWER: no depth rule configured, or the depth unread. Not false. */
  threshold_met: boolean | null;
  /** The boarding rule as a sentence — "Boards at 4 parked cars (min 45
   *  min between depth-rule boards) or 06:00 / 18:00 UTC; 2 car(s) parked
   *  now — below the dock threshold." Rendered VERBATIM on the yard
   *  board's rule line and the status page's dock line: the lens
   *  composes no boarding sentence of its own. Until dec9c9df it did —
   *  `boardsWhen()` rebuilt one here from the numeric fields — and when
   *  the server's wording moved (#371: the cooldown is the depth rule's,
   *  not the track's) the page kept saying the old sentence. Two
   *  derivations of one sentence diverge on every rule change; one
   *  cannot. */
  summary: string;
  /** Why the dock is not boarding RIGHT NOW — `track occupied (…)`,
   *  `cooldown — M min left`, `below threshold (…)` — or null when it
   *  boards on the conductor's next tick. Derived server-side from the
   *  conductor's own facts (the board rule's last firing, the open
   *  trains, the dock). Null on an older server, with `next_board` null
   *  beside it; the page then states the rule and never a hold. */
  held_because: string | null;
  /** A board is running now: its firing has no outcome yet and its train
   *  is not on the track (backlog 5b392fd4). `held_because` then reads
   *  "boarding in progress since HH:MMZ (…)" — a board at work, not a
   *  hold, so it is drawn without the `held:` word. The server omits the
   *  key when false, and an older server never sends it: both are false,
   *  because nothing here says a board is running. */
  board_in_progress: boolean;
  /** Minutes left of the DEPTH rule's cooldown — measured on that rule's
   *  own last firing, never on `last_board_at`. The server names the
   *  rule beside it (`cooldown_rule`, not parsed here: nothing renders
   *  it) and its `summary` says "between depth-rule boards", because a
   *  clock-window board neither waits for this nor resets it (43fb424f:
   *  two trains 16 min apart under a stated 45). */
  cooldown_remaining_minutes: number | null;
  /** When a board rule last fired (RFC3339), released or not — the
   *  newest across the depth rule AND the clock window, so it is the
   *  track's last board and not one rule's. */
  last_board_at: string | null;
  /** Whether the server read that firing. `unread` says `last_board_at`
   *  and `cooldown_remaining_minutes` are unknowns — not "it has never
   *  boarded" and not "no cooldown is running", which is how the pair
   *  reads on its own and is the answer that lets something proceed. */
  last_board_reading: ReadState | null;
  /** "boards on the next tick once …" — never a time of day; the depth
   *  rule has no clock. Null on a server that does not send it. */
  next_board: string | null;
}>;

export type RecentTrain = Readonly<{
  id: string;
  title: string;
  outcome: string;
  journey_seconds: number | null;
}>;

/** A green gate-run no car claims and nobody held — gated, then
 *  forgotten. THE authoritative answer to "is this green still owed a
 *  car?": the marker list that decides it (`superseded`, `rerailed_to`,
 *  `park_skipped`) lives once, in boss-jobs' `stranded` module, and the
 *  row arrives complete enough to draw — packet and head included — so
 *  no lens has to re-derive it from a window of gate-runs. Doing that
 *  is what drew a phantom wagon for a re-railed branch all day on
 *  2026-09-10 (CLAUDE.md §9a). */
export type StrandedGreen = Readonly<{
  branch: string;
  /** The gate-run packet behind the row. '' on a server that predates
   *  the field — a row that cannot be opened, never a fabricated id. */
  packet_id: string;
  sha: string | null;
  /** When the gate-run opened: an RFC3339 instant when the packet
   *  carries one, else the bare date. */
  since: string;
}>;

/** A green gate-run an operator HELD off the dock on purpose — the
 *  other half of the stranded predicate (the Rust `HeldGreen`). It
 *  carries its reason so the page can say "held — <why>" in a neutral
 *  colour: a brake deliberately on is not an alarm. */
export type HeldGreen = Readonly<{
  branch: string;
  reason: string;
  since: string;
  packet_id: string;
  sha: string | null;
}>;

/** One gate currently being assessed — an open gate-run with no verdict
 *  yet. The Approach draws these into its parallel gate SLOTS. */
export type ActiveGate = Readonly<{
  branch: string;
  packet_id: string;
  /** An RFC3339 instant when the packet carries `opened_at`, else the
   *  bare opened_on date. Readers treat it as an instant only when it
   *  contains a `T` and parses — a bare date parses as midnight and
   *  would draw hours of elapsed that never happened. */
  since: string;
  /** The server's own reading that this run has outlived the runner's
   *  usual duration — a Job that died without reporting looks exactly
   *  like a slow one from here, and the bay must say so. Absent on an
   *  older server → false: no fabricated alarm. */
  stale: boolean;
  /** The pr-train this run tests when it is a TRAIN gate (128b5496) —
   *  absent or null for a car's gate. The floor draws such a bay as the
   *  train under test, not as a PR car (2026-09-14). */
  train?: string | null;
  /** When the run's Job was created (`launched_at`) — null on a run
   *  filed before 2026-09-28, or from an older server. */
  launched_at?: string | null;
  /** Seconds it waited in line before its Job existed; null when the
   *  record cannot say — an unknown wait, never a zero one. */
  queued_seconds?: number | null;
  /** Seconds its Job has run, as the server read it. */
  running_seconds?: number | null;
  /** The server's word that this run has RUNNING past twice the median
   *  running time — the bay worth a look (backlog 4d088a7e). Absent on
   *  an older server → false: no fabricated alarm. */
  troubled?: boolean;
}>;

/** One gate-run WAITING for a slot — filed and ordered, but not running.
 *  `boss gate --wait` takes a place in line when every bay is busy
 *  instead of refusing, and a queued run correctly occupies no bay; with
 *  nothing drawing it, three busy bays and two waiting looked exactly
 *  like three busy bays, and a queued gate was indistinguishable from
 *  one that never launched. Mirrors the Rust `QueuedGate`. */
export type QueuedGate = Readonly<{
  branch: string;
  packet_id: string;
  next_owner?: string | null;
  /** When the place in line was taken (RFC3339) — the ordering key. */
  queued_at: string;
  /** Place in line, 1-based, oldest first. */
  position: number;
  /** How long it has waited, seconds; null when the server had no clock
   *  or no parseable stamp. */
  waiting_seconds: number | null;
  /** How much longer it expects to wait, seconds — derived server-side
   *  from the MEASURED gate duration. Null when nothing was measured. */
  estimated_wait_seconds: number | null;
  /** As on ActiveGate: the train this run tests, when it is a train gate. */
  train?: string | null;
}>;

/** The gate slots the Approach renders: `capacity` (from the delivery
 *  policy — never a constant baked into the page), the runs occupying
 *  them right now, and the line waiting for one. */
export type Gates = Readonly<{
  capacity: number;
  active: readonly ActiveGate[];
  /** The queue, in the server's order. Empty on a server that predates
   *  the reading — an empty lane, never a fabricated one. */
  queued: readonly QueuedGate[];
  /** The gate duration the server MEASURED (median seconds) that every
   *  estimate above derives from; null when it measured nothing. */
  typical_seconds: number | null;
}>;

/** A car whose most-recent gate-run is red — waiting for rework.
 *  Mirrors the Rust `GaragedCar`. */
export type GaragedCar = Readonly<{
  branch: string;
  failed_check: string | null;
  /** WHY, in one line: the first line of the failed check's excerpt
   *  that reads as the failure, as the server picks it off the
   *  receipt's `fails_excerpt` (#372). Absent on a server from before
   *  the reading; null when the receipt carries no excerpt (every one
   *  before #372) — an absence, never a fabricated why (6730dccb). */
  failed_line?: string | null;
  since: string;
  packet_id: string;
  sha: string | null;
}>;

/** A car whose most-recent gate-run was never JUDGED — `lost` (the
 *  runner died before saying anything) or `unreadable` (the receipt
 *  would not parse). The gate exit, not the garage: the change asked a
 *  question and got no answer, which must read neither as rework nor as
 *  fine. Mirrors the Rust `LimboCar`. */
export type LimboCar = Readonly<{
  branch: string;
  /** `lost` / `unreadable`, as recorded. */
  verdict: string;
  since: string;
  packet_id: string;
  sha: string | null;
}>;

export type PolicyThresholds = Readonly<{
  stall_hours: number | null;
  max_red_trains: number | null;
}>;

/** The conductor's liveness, read from its own firing record (the Rust
 *  `ConductorHealth`). `silent` is THE field the board defers to: while
 *  it is true, every section the conductor writes is last-known-good,
 *  not current. Every unknown stays null — no firing or no clock is
 *  "cannot tell", never dressed up as health or alarm. */
export type ConductorHealth = Readonly<{
  last_seen: string | null;
  silent_for_minutes: number | null;
  expected_every_minutes: number | null;
  silent: boolean;
  /** The verb of the heartbeat rule (`reconcile`), read from its
   *  registry row. It used to carry the rule's NAME (`train-reconcile`)
   *  under a "last rule" label; the label now matches the fact. */
  last_verb: string | null;
  last_rc: number | null;
  /** WHY THE FIRING WAS NOT READ for this caller, when the server
   *  withheld it (backlog d0058c92): the heartbeat is the cadence record,
   *  not scoped by packet, and this caller's scope does not read every
   *  packet. The nulls above are then nobody's reading, and the block is
   *  drawn as "not in your policy scope" — never "no firing on record"
   *  (bd506215). Null for a caller who reads every packet. */
  withheld: string | null;
}>;

/** Whether a car's channel evidence exists — the server's judgement of
 *  one car on its arrivals siding (the Rust `landing::Landing`, tagged
 *  on `kind`). EACH SIDING LANDS ON ITS OWN EVIDENCE (design c6bd173e,
 *  car 3 — edae6e8b): a config car on the cluster converge packet that
 *  applied its manifests, an infra car on the host converge packets, a
 *  software car on the train's converged step. `landed` names the
 *  evidence; `converging` names what is awaited; `unread` says the
 *  server's window of converge packets began after the merge, so it
 *  could not judge — which is not "converging", and the floor must not
 *  draw it as such. */
export type Landing =
  | Readonly<{ kind: 'landed'; evidence: string; at: string | null }>
  | Readonly<{ kind: 'converging'; awaiting: string }>
  | Readonly<{ kind: 'unread'; why: string }>;

/** One car of a merged train on its siding, as the server judged it. */
export type SidingCar = Readonly<{
  /** The car's packet id — the floor joins on it. */
  id: string;
  branch: string | null;
  /** The train that carried it. */
  train: string;
  /** The siding: the car's channel, software when the server names one
   *  this reader has no siding for (the same default a car reads). */
  channel: DeliveryChannel;
  /** Null for a landing kind this reader does not know: no reading. */
  landing: Landing | null;
}>;

export type YardStatus = Readonly<{
  trains: readonly TrainStatus[];
  dock: readonly DockCar[];
  release_phase?: readonly DockReleaseRow[];
  boarding: BoardingPredicate;
  recent: readonly RecentTrain[];
  stranded: readonly StrandedGreen[];
  /** Empty on a server that predates the reading. */
  held: readonly HeldGreen[];
  /** Cars standing ON the dock that cannot board — the other held lane,
   *  and the only surface that names them once the loading-dock station
   *  row stops listing them. Empty on a server that predates it. */
  held_cars: readonly HeldCar[];
  gates: Gates;
  gate_queue_supervision?: Readonly<{ state: 'completed' | 'unknown'; reason: string | null;
    last_observed?: string | null;
    retained?: readonly Readonly<{ packet: string; reason: string }>[] }>;
  garage: readonly GaragedCar[];
  /** The gate exit. Empty on a server that predates the reading. */
  limbo: readonly LimboCar[];
  policy: PolicyThresholds;
  /** `null` on a server that predates the reading — rendered as "no
   *  reading", never as a healthy conductor. */
  conductor: ConductorHealth | null;
  /** How the recency lanes (slots, garage, limbo, stranded) were read:
   *  the newest `window` gate-runs, and whether the record held more
   *  (`truncated`). The held lane is NOT bounded by this — it is read
   *  from the record by its hold (2fa96d34: a held green fell off the
   *  window and the lane said none held). `null` on a server that
   *  predates the reading. */
  gate_runs: GateRunWindow | null;
  /** The arrivals sidings, one row per car of every merged train the
   *  server judged. Empty on a server that predates the lane — the
   *  floor then reads "landed" off the train, as before. */
  sidings: readonly SidingCar[];
  now: string;
}>;

export type GateRunWindow = Readonly<{ truncated: boolean; window: number }>;

// ---------------------------------------------------------------------
// Parse — once, at the fetch site (house style). Throws on a bad shape
// so an outage renders `failed`, never a false-empty yard.
// ---------------------------------------------------------------------

function asObject(raw: unknown, where: string): Record<string, unknown> {
  if (typeof raw !== 'object' || raw === null) {
    throw new Error(`${where}: expected an object`);
  }
  return raw as Record<string, unknown>;
}

/** Like `asObject`, but a missing/null section defaults to `{}` rather
 *  than throwing — the top-level payload must be an object (an outage is
 *  a failure), but an absent optional SECTION degrades to its empty
 *  shape. */
function asObjectOrEmpty(raw: unknown): Record<string, unknown> {
  return typeof raw === 'object' && raw !== null ? (raw as Record<string, unknown>) : {};
}

function parseBlock(raw: unknown): TrainBlock | null {
  if (raw === null || raw === undefined) return null;
  const o = asObject(raw, 'block');
  switch (o.kind) {
    case 'deploy-blocked':
      return {
        kind: 'deploy-blocked',
        reason: String(o.reason ?? ''),
        since: typeof o.since === 'string' ? o.since : null,
      };
    case 'ci-red':
      return { kind: 'ci-red', checks: typeof o.checks === 'string' ? o.checks : null };
    case 'converge-overdue':
      return { kind: 'converge-overdue' };
    case 'stalled':
    case 'pre-pr-stalled':
      return { kind: o.kind, since: String(o.since ?? '') };
    default:
      // An unknown block kind is not a reason to fail the whole page —
      // a newer conductor may write one this build doesn't model — so it
      // renders as "no known block" rather than throwing. The phase
      // still tells the operator where the train is.
      return null;
  }
}

/** The ETA off the wire. An absent field, and a `kind` this build does
 *  not model, both read as "no estimate" WITH a reason rather than
 *  failing the page or inventing a number — the same forgiving shape
 *  `parseBlock` uses for an unknown block kind. */
function parseEta(raw: unknown): TrainEta {
  const o = asObjectOrEmpty(raw);
  if (o.kind === 'estimate') {
    return {
      kind: 'estimate',
      leg: String(o.leg ?? ''),
      remaining_seconds: Number(o.remaining_seconds ?? 0),
      remaining_low_seconds: Number(o.remaining_low_seconds ?? 0),
      remaining_high_seconds: Number(o.remaining_high_seconds ?? 0),
      sample_size: Number(o.sample_size ?? 0),
      basis: String(o.basis ?? ''),
      overdue: o.overdue === true,
    };
  }
  if (o.kind === 'unknown' && typeof o.reason === 'string') {
    return { kind: 'unknown', reason: o.reason };
  }
  return {
    kind: 'unknown',
    reason: 'this server sent no arrival estimate for the train',
  };
}

function parseTrain(raw: unknown): TrainStatus {
  const o = asObject(raw, 'train');
  return {
    id: String(o.id ?? ''),
    title: String(o.title ?? ''),
    phase: o.phase as TrainPhase,
    at_step: typeof o.at_step === 'string' ? o.at_step : null,
    block: parseBlock(o.block),
    ci_result: typeof o.ci_result === 'string' ? o.ci_result : null,
    pr_url: typeof o.pr_url === 'string' ? o.pr_url : null,
    car_count: Number(o.car_count ?? 0),
    channel: parseChannel(o.channel),
    boarded_at: typeof o.boarded_at === 'string' ? o.boarded_at : null,
    eta: parseEta(o.eta),
  };
}

/** The train's channel when it names one of the four sidings; null
 *  otherwise. Deliberately NOT `deliveryChannelOf` (which lands an
 *  unknown car on software): a car without a stamp still ships, but a
 *  train without one is simply older than the stamp. */
function parseChannel(v: unknown): DeliveryChannel | null {
  return (DELIVERY_CHANNELS as readonly unknown[]).includes(v) ? (v as DeliveryChannel) : null;
}

function parseDockCar(raw: unknown): DockCar {
  const o = asObject(raw, 'dock car');
  const red_trains = parseRedTrains(o.red_trains);
  return {
    id: String(o.id ?? ''),
    title: String(o.title ?? ''),
    branch: typeof o.branch === 'string' ? o.branch : null,
    parked_since: String(o.parked_since ?? ''),
    // Set only when stated, so `'red_trains' in row` and `?? fallback`
    // both read "the server said nothing" on an older server.
    ...(red_trains === undefined ? {} : { red_trains }),
  };
}

function parseDockReleaseRow(raw: unknown): DockReleaseRow {
  const row = asObject(raw, 'dock release step');
  const reasons = Array.isArray(row.reasons)
    ? row.reasons.filter((reason): reason is string => typeof reason === 'string')
    : [];
  return { ...parseDockCar(row), reasons };
}

/** A strike count as the server states it: a non-negative integer, 0
 *  included. Anything else — absent, a string, a negative, a fraction —
 *  is NOT a count and reads as "not stated", never as 0 (a stated 0 is a
 *  clean car; an unstated one lets the reader fall back). */
function parseRedTrains(raw: unknown): number | undefined {
  return typeof raw === 'number' && Number.isInteger(raw) && raw >= 0 ? raw : undefined;
}

/** A held car is a dock row plus its reason — parsed through the same
 *  dock-row reader, so the two cannot drift, with the blank-reason rule
 *  the held-green lane already states. */
function parseHeldCar(raw: unknown): HeldCar {
  const o = asObjectOrEmpty(raw);
  const reason = typeof o.reason === 'string' && o.reason !== '' ? o.reason : 'no reason recorded';
  return {
    ...parseDockCar(raw),
    reason,
    ...(isHeldCarOwed(o.owed) ? { owed: o.owed } : {}),
    release: parseReleaseDecision(o.release),
    auto_release: parseAutoRelease(o.auto_release),
    // Every field the panel draws is copied here by name: a key this
    // literal leaves out never reaches the row (review b639b5cf F1).
    folded_into: typeof o.folded_into === 'string' && o.folded_into.trim() !== '' ? o.folded_into.trim() : null,
    carrier_spent:
      typeof o.carrier_spent === 'string' && o.carrier_spent.trim() !== '' ? o.carrier_spent.trim() : null,
    landed_in: parseLandedIn(o.landed_in),
  };
}

function parseLandedIn(raw: unknown): HeldCar['landed_in'] {
  const o = asObjectOrEmpty(raw);
  if (typeof o.carrier !== 'string' || o.carrier.trim() === '') return null;
  return { carrier: o.carrier.trim(), refusal: typeof o.refusal === 'string' ? o.refusal : null };
}

/** The release rule's record, or `null` when the server stated none. A
 *  record with no readable `why` is still a record: it is shown, said as
 *  unreadable, rather than dropped (the server does the same). */
export function parseAutoRelease(raw: unknown): AutoRelease | null {
  if (typeof raw !== 'object' || raw === null) return null;
  const o = raw as Record<string, unknown>;
  const str = (v: unknown): string | null => (typeof v === 'string' && v !== '' ? v : null);
  return {
    review: str(o.review),
    outcome: str(o.outcome),
    why: str(o.why) ?? 'an unreadable release-rule record',
    by: str(o.by),
    at: str(o.at),
  };
}

/** The server's decision, or `null` when it stated none. `releasable`
 *  is true ONLY when the server said exactly `true`: a missing or
 *  malformed answer never offers the button. */
export function parseReleaseDecision(raw: unknown): ReleaseDecision | null {
  if (typeof raw !== 'object' || raw === null) return null;
  const o = raw as Record<string, unknown>;
  const str = (v: unknown): string | null => (typeof v === 'string' && v !== '' ? v : null);
  const m = (typeof o.reviewer_model === 'object' && o.reviewer_model !== null
    ? o.reviewer_model
    : {}) as Record<string, unknown>;
  return {
    review: str(o.review),
    verdict: str(o.verdict),
    reviewed_sha: str(o.reviewed_sha),
    head: str(o.head),
    head_matches: typeof o.head_matches === 'boolean' ? o.head_matches : null,
    safe_line: str(o.safe_line),
    model: str(m.says),
    model_differs: m.matches === false,
    releasable: o.releasable === true,
    refusal: str(o.refusal),
  };
}

/** The role the page offers Release to: the yard's write role, the one
 *  the cancel button uses. Affordance, not the gate. The gate is the
 *  merge door's step update, which the release door writes through. */
export const RELEASE_ROLE = CANCEL_ROLE;

/** The held cars the yard may release now, each by the server's own
 *  answer — what the "release every reviewed car" control lists before
 *  it asks for one confirmation. */
export function releasableHeld(held: readonly HeldCar[]): readonly HeldCar[] {
  return held.filter(h => h.release?.releasable === true && h.release.review !== null);
}

/** What the yard's Release control posts: the review it rests on, and
 *  the hold the row SHOWED — its reason and the head it was placed at —
 *  so the door lifts that hold or refuses (review 792b871a N1). A hold
 *  rewritten between the 15 s read and the click is refused, never
 *  lifted on a review that did not judge it. No head (the door judges
 *  at the hold's) and no actor (the session the API authenticated). */
export type ReleaseBody = Readonly<{
  review: string;
  hold: Readonly<{ reason: string; sha: string | null }>;
}>;

export function releaseBody(h: HeldCar): ReleaseBody | null {
  const d = h.release;
  if (d === null || d === undefined || d.review === null) return null;
  return { review: d.review, hold: { reason: h.reason, sha: d.head } };
}

/** Ask the one release door for a held car, and answer in its words.
 *  Every page that offers the release calls this: the held-cars table and
 *  the car's own review step (backlog d13c6642). */
export async function postRelease(h: HeldCar): Promise<Readonly<{ ok: boolean; text: string }>> {
  const body = releaseBody(h);
  if (body === null) return { ok: false, text: 'no review run to release on' };
  try {
    const r = await fetch(`/api/jobs/${encodeURIComponent(h.id)}/release`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body),
    });
    const text = (await r.text()).trim();
    return r.ok
      ? { ok: true, text: 'released — it boards at the next tick' }
      : { ok: false, text: `HTTP ${r.status}${text ? ` — ${text}` : ''}` };
  } catch (e) {
    return { ok: false, text: e instanceof Error ? e.message : String(e) };
  }
}

/** Ask the one door that ends a held car whose work landed inside another
 *  (`POST /api/jobs/{car}/retire-twin`, backlog 36845335), naming the
 *  carrier the row SHOWED, and answer in its words. */
export async function postCloseTwin(h: HeldCar): Promise<Readonly<{ ok: boolean; text: string }>> {
  const carrier = h.landed_in?.carrier;
  if (carrier === undefined) return { ok: false, text: 'no car is named as having carried its work' };
  try {
    const r = await fetch(`/api/jobs/${encodeURIComponent(h.id)}/retire-twin`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ carrier }),
    });
    const text = (await r.text()).trim();
    return r.ok
      ? { ok: true, text: `closed: its work landed in car ${carrier.slice(0, 8)}` }
      : { ok: false, text: `HTTP ${r.status}${text ? ` — ${text}` : ''}` };
  } catch (e) {
    return { ok: false, text: e instanceof Error ? e.message : String(e) };
  }
}

/** What the yard's Undo control posts to `POST /api/jobs/{car}/unfold`
 *  (design 2f75d67d Q1, backlog 6e6ab9ac): the reason, and the full id of
 *  the carrier the row SHOWED, so a car folded elsewhere since keeps that
 *  newer fold. Null for a blank reason, which the door refuses. */
export type UnfoldAsk = Readonly<{ why: string; folded_into: string }>;

export function unfoldAsk(into: string, why: string): UnfoldAsk | null {
  return why.trim() === '' ? null : { why: why.trim(), folded_into: into };
}

/** The unfold door's answer as the row prints it. A refusal and a
 *  part-way stop are the door's own words, whole. An OK says what became
 *  of the claim on the carrier, which can be left standing; an OK that is
 *  not the door's record is shown as it came and claims no undo. */
export function unfoldSaid(ok: boolean, status: number, body: string): string {
  if (ok) {
    try {
      const o = asObjectOrEmpty(JSON.parse(body));
      if (typeof o.carrier === 'string' && typeof o.claim === 'string') {
        return `fold into car ${o.carrier.slice(0, 8)} undone; its claim on that car: ${o.claim}`;
      }
    } catch {
      // Not JSON: shown as it came, below.
    }
  }
  const text = body.trim();
  return `HTTP ${status}${text ? ` — ${text}` : ''}`;
}

/** What the car reads as NOW, off the yard's own read and never off the
 *  door's answer: the door can answer 409 'Nothing was written' after it
 *  cleared the mark (backlog d2940c88). A read that failed, or one that
 *  does not list the car, says so; neither is a fold that is gone. */
export function foldNow(status: Remote<YardStatus>, id: string): string {
  if (status.kind === 'loading') return 'reading the car again…';
  if (status.kind === 'failed') {
    return `the yard could not be read again (${status.error}), so whether the fold still stands is not known here`;
  }
  const car = status.data.held_cars.find(h => h.id === id);
  if (car === undefined) return 'the car is not among the held cars this read lists; open its packet to see why';
  return car.folded_into
    ? `the car now reads: folded into car ${car.folded_into.slice(0, 8)}`
    : `the car now reads: not folded, and held (${car.reason})`;
}

/** Did the reviewer answer "no" on its SAFE TO RELEASE WITHOUT DAVID
 *  line? The Release-all confirmation marks such a car (review 4822764d
 *  N1). Only the answer after the colon is read, and only a leading
 *  word "no" counts: the line is the reviewer's prose, shown and never
 *  judged by the door, so anything less plain is left unmarked and
 *  read in full beside it. */
export function safeSaysNo(line: string | null): boolean {
  if (line === null) return false;
  const answer = line.slice(line.indexOf(':') + 1).trim().toLowerCase();
  return /^no\b/.test(answer);
}

/** A sha as the row shows it. */
export function shortSha(sha: string | null): string {
  return sha === null ? '—' : sha.slice(0, 8);
}

/** A reading the server states, or `null` when it states none. Anything
 *  else — an older server, a missing key, a typo — is "not stated", never
 *  `read`: claiming a read that was never stated is the defect this field
 *  exists to report. */
function parseReadState(raw: unknown): ReadState | null {
  return raw === 'read' || raw === 'unread' || raw === 'withheld' ? raw : null;
}

function parseBoarding(raw: unknown): BoardingPredicate {
  const o = asObjectOrEmpty(raw);
  return {
    dock_threshold: typeof o.dock_threshold === 'number' ? o.dock_threshold : null,
    cooldown_minutes: typeof o.cooldown_minutes === 'number' ? o.cooldown_minutes : null,
    at_times: Array.isArray(o.at_times) ? o.at_times.map(String) : [],
    cadence_reading: parseReadState(o.cadence_reading),
    // `?? 0` would turn the server's "I could not read the dock" into
    // "the dock is empty" — the defect in a new place (efe6ef10). An
    // absent key is no reading either.
    dock_depth: typeof o.dock_depth === 'number' ? o.dock_depth : null,
    threshold_met: typeof o.threshold_met === 'boolean' ? o.threshold_met : null,
    summary: String(o.summary ?? ''),
    // The hold: absent → null in every field. Never default a hold that
    // is not there, and never a "boards on the next tick" the server did
    // not say.
    held_because: typeof o.held_because === 'string' ? o.held_because : null,
    board_in_progress: o.board_in_progress === true,
    cooldown_remaining_minutes:
      typeof o.cooldown_remaining_minutes === 'number' ? o.cooldown_remaining_minutes : null,
    last_board_at: typeof o.last_board_at === 'string' ? o.last_board_at : null,
    last_board_reading: parseReadState(o.last_board_reading),
    next_board: typeof o.next_board === 'string' ? o.next_board : null,
  };
}

function parseRecent(raw: unknown): RecentTrain {
  const o = asObject(raw, 'recent train');
  return {
    id: String(o.id ?? ''),
    title: String(o.title ?? ''),
    outcome: String(o.outcome ?? 'unknown'),
    journey_seconds: typeof o.journey_seconds === 'number' ? o.journey_seconds : null,
  };
}

function parsePolicy(raw: unknown): PolicyThresholds {
  const o = asObjectOrEmpty(raw);
  return {
    stall_hours: typeof o.stall_hours === 'number' ? o.stall_hours : null,
    max_red_trains: typeof o.max_red_trains === 'number' ? o.max_red_trains : null,
  };
}

function parseActiveGate(raw: unknown): ActiveGate {
  const o = asObject(raw, 'active gate');
  return {
    branch: String(o.branch ?? ''),
    packet_id: String(o.packet_id ?? ''),
    since: String(o.since ?? ''),
    stale: o.stale === true,
    launched_at: typeof o.launched_at === 'string' ? o.launched_at : null,
    queued_seconds: typeof o.queued_seconds === 'number' ? o.queued_seconds : null,
    running_seconds: typeof o.running_seconds === 'number' ? o.running_seconds : null,
    troubled: o.troubled === true,
  };
}

function parseGateSupervision(raw: unknown): NonNullable<YardStatus['gate_queue_supervision']> {
  const o = typeof raw === 'object' && raw !== null ? raw as Record<string, unknown> : {};
  const object = (value: unknown): Record<string, unknown> => typeof value === 'object' && value !== null ? value as Record<string, unknown> : {};
  const retained = object(object(o.observation).report).retained;
  const historical = object(o.last_successful);
  const stamp = object(object(object(historical.record).detail).observations).gate_queue;
  const observed = object(stamp).observed_at;
  return {
    state: o.contract_version === 1 && o.state === 'completed' ? 'completed' : 'unknown',
    reason: typeof o.reason === 'string' ? o.reason : null,
    last_observed: o.last_successful === undefined ? undefined
      : historical.state === 'observed' && typeof observed === 'string' && Number.isFinite(Date.parse(observed)) ? observed : null,
    retained: Array.isArray(retained) ? retained.flatMap((value: unknown) => {
      const row = object(value);
      return typeof row.packet === 'string' && typeof row.reason === 'string'
        ? [{ packet: row.packet, reason: row.reason }] : [];
    }) : [],
  };
}

export function gateSupervisionLabel(reading: YardStatus['gate_queue_supervision'], packet?: string): string {
  if (reading?.state === 'completed') {
    const reasons = reading.retained?.filter(row => row.packet === packet).map(row => row.reason);
    return reasons?.length ? `retained: ${reasons.join('; ')}` : 'supervision observed';
  }
  const unavailable = reading?.reason ? `supervision unknown: ${reading.reason}` : 'supervision unknown';
  return reading?.last_observed === undefined ? unavailable
    : `${unavailable} · last observed ${reading.last_observed ?? 'unknown'}`;
}

function parseQueuedGate(raw: unknown): QueuedGate {
  const o = asObject(raw, 'queued gate');
  return {
    branch: String(o.branch ?? ''),
    packet_id: String(o.packet_id ?? ''),
    next_owner: typeof o.next_owner === 'string' && o.next_owner.length > 0 ? o.next_owner : null,
    queued_at: String(o.queued_at ?? ''),
    position: Number(o.position ?? 0),
    // A wait the server could not derive stays unknown — never zero,
    // which would read as "about to start".
    waiting_seconds: typeof o.waiting_seconds === 'number' ? o.waiting_seconds : null,
    estimated_wait_seconds:
      typeof o.estimated_wait_seconds === 'number' ? o.estimated_wait_seconds : null,
  };
}

/** The gate section. Capacity comes from the policy server-side; an
 *  absent section degrades to zero capacity + no active gates rather
 *  than throwing — a build talking to an older backend still renders. */
function parseGates(raw: unknown): Gates {
  const o = asObjectOrEmpty(raw);
  return {
    capacity: typeof o.capacity === 'number' ? o.capacity : 0,
    active: Array.isArray(o.active) ? o.active.map(parseActiveGate) : [],
    queued: Array.isArray(o.queued) ? o.queued.map(parseQueuedGate) : [],
    typical_seconds: typeof o.typical_seconds === 'number' ? o.typical_seconds : null,
  };
}

/** The packet a lane row names, and the head it gated. Shared by every
 *  lane because every lane row is one gate-run: '' for a packet id a
 *  server did not send (the row then opens nothing, rather than opening
 *  the wrong thing) and null for a head nobody recorded. */
function parsePacket(o: Record<string, unknown>): { packet_id: string; sha: string | null } {
  return {
    packet_id: typeof o.packet_id === 'string' ? o.packet_id : '',
    sha: typeof o.sha === 'string' && o.sha !== '' ? o.sha : null,
  };
}

function parseGaragedCar(raw: unknown): GaragedCar {
  const o = asObject(raw, 'garaged car');
  return {
    branch: String(o.branch ?? ''),
    failed_check: typeof o.failed_check === 'string' ? o.failed_check : null,
    failed_line: typeof o.failed_line === 'string' && o.failed_line !== '' ? o.failed_line : null,
    since: String(o.since ?? ''),
    ...parsePacket(o),
  };
}

function parseLimboCar(raw: unknown): LimboCar {
  const o = asObject(raw, 'limbo car');
  return {
    branch: String(o.branch ?? ''),
    verdict: typeof o.verdict === 'string' ? o.verdict : '',
    since: String(o.since ?? ''),
    ...parsePacket(o),
  };
}

function parseStrandedGreen(raw: unknown): StrandedGreen {
  const o = asObjectOrEmpty(raw);
  return {
    branch: String(o.branch ?? ''),
    since: String(o.since ?? ''),
    ...parsePacket(o),
  };
}

/** The gate-run window marker — both keys stated, or no reading. */
function parseGateRunWindow(truncated: unknown, window: unknown): GateRunWindow | null {
  if (typeof truncated !== 'boolean' || typeof window !== 'number') return null;
  return { truncated, window };
}

/** The conductor block. Absent on an older server → `null` (the page
 *  says "no reading"); present with unknowns → nulls, never defaults. */
function parseConductor(raw: unknown): ConductorHealth | null {
  if (typeof raw !== 'object' || raw === null) return null;
  const o = raw as Record<string, unknown>;
  return {
    last_seen: typeof o.last_seen === 'string' ? o.last_seen : null,
    silent_for_minutes: typeof o.silent_for_minutes === 'number' ? o.silent_for_minutes : null,
    expected_every_minutes:
      typeof o.expected_every_minutes === 'number' ? o.expected_every_minutes : null,
    silent: o.silent === true,
    last_verb: typeof o.last_verb === 'string' ? o.last_verb : null,
    last_rc: typeof o.last_rc === 'number' ? o.last_rc : null,
    withheld: typeof o.withheld === 'string' ? o.withheld : null,
  };
}

function parseLanding(raw: unknown): Landing | null {
  const o = asObjectOrEmpty(raw);
  switch (o.kind) {
    case 'landed':
      return { kind: 'landed', evidence: String(o.evidence ?? ''), at: typeof o.at === 'string' ? o.at : null };
    case 'converging':
      return { kind: 'converging', awaiting: String(o.awaiting ?? '') };
    case 'unread':
      return { kind: 'unread', why: String(o.why ?? '') };
    default:
      return null;
  }
}

function parseSidingCar(raw: unknown): SidingCar {
  const o = asObject(raw, 'siding car');
  return {
    id: String(o.id ?? ''),
    branch: typeof o.branch === 'string' ? o.branch : null,
    train: String(o.train ?? ''),
    channel: parseChannel(o.channel) ?? 'software',
    landing: parseLanding(o.landing),
  };
}

function parseHeldGreen(raw: unknown): HeldGreen {
  const o = asObjectOrEmpty(raw);
  return {
    branch: String(o.branch ?? ''),
    reason: typeof o.reason === 'string' && o.reason !== '' ? o.reason : 'no reason recorded',
    since: String(o.since ?? ''),
    ...parsePacket(o),
  };
}

export function parseYardStatus(raw: unknown): YardStatus {
  const o = asObject(raw, 'yard status');
  return {
    trains: Array.isArray(o.trains) ? o.trains.map(parseTrain) : [],
    dock: Array.isArray(o.dock) ? o.dock.map(parseDockCar) : [],
    ...(Array.isArray(o.release_phase) ? { release_phase: o.release_phase.map(parseDockReleaseRow) } : {}),
    boarding: parseBoarding(o.boarding),
    recent: Array.isArray(o.recent) ? o.recent.map(parseRecent) : [],
    stranded: Array.isArray(o.stranded) ? o.stranded.map(parseStrandedGreen) : [],
    held: Array.isArray(o.held) ? o.held.map(parseHeldGreen) : [],
    held_cars: Array.isArray(o.held_cars) ? o.held_cars.map(parseHeldCar) : [],
    gates: parseGates(o.gates),
    gate_queue_supervision: parseGateSupervision(o.gate_queue_supervision),
    garage: Array.isArray(o.garage) ? o.garage.map(parseGaragedCar) : [],
    limbo: Array.isArray(o.limbo) ? o.limbo.map(parseLimboCar) : [],
    policy: parsePolicy(o.policy),
    conductor: parseConductor(o.conductor),
    gate_runs: parseGateRunWindow(o.gate_runs_truncated, o.gate_run_window),
    sidings: Array.isArray(o.sidings) ? o.sidings.map(parseSidingCar) : [],
    now: String(o.now ?? ''),
  };
}

export async function fetchYardStatus(): Promise<Remote<YardStatus>> {
  return fetchRemote('/api/yard/status', parseYardStatus);
}

// ---------------------------------------------------------------------
// Pure derive helpers — testable without a DOM.
// ---------------------------------------------------------------------

/** The phase, spelled for a human. Mirrors the Rust `TrainPhase::label`
 *  so the two ends read the same. */
export function phaseLabel(phase: TrainPhase): string {
  switch (phase) {
    case 'boarding':
      return 'boarding';
    case 'awaiting-ci':
      return 'awaiting CI';
    case 'awaiting-merge':
      return 'awaiting merge';
    case 'deploying':
      return 'deploying';
    case 'converging':
      return 'awaiting cluster convergence';
    case 'arrived':
      return 'arrived';
  }
}

/** The one-line explanation of a block, for the operator — the thing
 *  the incident wanted surfaced. `null` when the train is not blocked. */
export function blockLabel(block: TrainBlock | null): string | null {
  if (!block) return null;
  switch (block.kind) {
    case 'deploy-blocked':
      return `DEPLOY BLOCKED — ${block.reason}`;
    case 'ci-red':
      return block.checks ? `CI RED — ${block.checks}` : 'CI RED';
    case 'converge-overdue':
      return 'CONVERGE OVERDUE — the cluster has not converged past threshold';
    case 'stalled':
      return 'STALLED — no step completed inside the policy window';
    case 'pre-pr-stalled':
      return 'STALLED BEFORE PR — the train passed the boarding time limit';
  }
}

/** A blocked train reads as an error; everything in transit is boring by
 *  construction (green). Used to pick the row tone. */
export function trainTone(t: TrainStatus): 'err' | 'active' | 'muted' {
  if (t.block) return 'err';
  if (t.phase === 'arrived') return 'muted';
  return 'active';
}

/** Journey time as a short human string — minutes under an hour, else
 *  hours to one decimal. `null` when the record carried no timing. */
export function journeyText(seconds: number | null): string {
  if (seconds === null) return '—';
  if (seconds < 3600) return `${Math.round(seconds / 60)}m`;
  return `${Math.round((seconds / 3600) * 10) / 10}h`;
}

/** The dock table's `reds` cell — the conductor's `red_trains` stamp on
 *  a parked car, as words. Blank for a clean car (and for an older server
 *  that states no count), so a clean row reads exactly as it did; `1 red`
 *  / `N reds` otherwise. The status table is the reading an operator uses
 *  to decide what to look at before the next board, and until 2026-09-14
 *  a car one red away from being held read identical to a clean one
 *  there, though the row already carried the count (cb6714de). */
export function redsCell(n: number | undefined): string {
  if (n === undefined || n <= 0) return '';
  return `${n} red${n === 1 ? '' : 's'}`;
}

/** One gate slot: either the car being assessed in it, or empty. */
export type GateSlot =
  | { readonly kind: 'occupied'; readonly gate: ActiveGate }
  | { readonly kind: 'empty' };

/** The `capacity` slots, filled left-to-right by the active gates (the
 *  server already sorts them deterministically by `since` then branch),
 *  the rest empty. Over-admission is possible against a race — the count
 *  is best-effort — so more active gates than capacity widen the array to
 *  hold them all rather than dropping a running gate off the visual: a
 *  slot the operator can't see is worse than one more than the bound. */
/** A queued run's one line: its place in line, what it has waited, and
 *  the server's measured estimate. Each part is dropped when the record
 *  does not carry it — an unknown wait is left unsaid rather than drawn
 *  as a number the page invented. A zero estimate is a bay standing
 *  free, which is a real state: `boss gate` queues on the count it saw
 *  and a slot can free before its next poll. */
export function queueLabel(q: QueuedGate): string {
  const parts = [q.position > 0 ? `#${q.position} in line` : 'position unknown'];
  if (q.waiting_seconds !== null) parts.push(`waiting ${journeyText(q.waiting_seconds)}`);
  if (q.position > 0 && q.estimated_wait_seconds !== null) {
    parts.push(
      q.estimated_wait_seconds === 0
        ? 'a slot is free now'
        : `est. ~${journeyText(q.estimated_wait_seconds)}`,
    );
  }
  return parts.join(' · ');
}

/** A bay's two ages and the median beside them — queued for, running
 *  for, and the measured median running time (backlog 4d088a7e: a gate
 *  queued 46 minutes and running 14 read "going for an hour" on every
 *  surface). What the record cannot say is said as unknown, never as a
 *  number the page invented. */
export function bayTimes(g: ActiveGate, typicalSeconds: number | null): string {
  const waited = g.queued_seconds ?? null;
  const queued = waited !== null ? `queued ${journeyText(waited)}` : 'wait unrecorded';
  const running = `running ${journeyText(g.running_seconds ?? null)}`;
  const median = typicalSeconds !== null ? `median ${journeyText(typicalSeconds)}` : 'no median measured';
  return `${queued} · ${running} · ${median}`;
}

/** Where a packet stands at the gates, for its own page: in a bay (its
 *  two ages and the median, and the server's troubled word), in the line
 *  (its place and wait), or nowhere — null, and the page draws nothing. */
export type GateStanding = Readonly<{ kind: 'running' | 'queued'; text: string; troubled: boolean }>;

export function gateStanding(gates: Gates, packetId: string): GateStanding | null {
  const bay = gates.active.find(g => g.packet_id === packetId);
  if (bay) return { kind: 'running', text: bayTimes(bay, gates.typical_seconds), troubled: bay.troubled === true };
  const q = gates.queued.find(g => g.packet_id === packetId);
  if (q) return { kind: 'queued', text: queueLabel(q), troubled: false };
  return null;
}

/** A SETTLED run's two ages, read off its own stamps: `launched_at` less
 *  `opened_at` in line, `closed_at` less `launched_at` running. Null
 *  unless all three parse — a run filed before the launch stamp has one
 *  age, and the page does not split it by guessing. */
export function settledGateTimes(metadata: Readonly<Record<string, unknown>> | undefined): string | null {
  const at = (k: string): number => {
    const v = metadata?.[k];
    return typeof v === 'string' ? Date.parse(v) : Number.NaN;
  };
  const [opened, launched, closed] = [at('opened_at'), at('launched_at'), at('closed_at')];
  if ([opened, launched, closed].some(Number.isNaN)) return null;
  return `queued ${journeyText(Math.max(launched - opened, 0) / 1000)} · ran ${journeyText(Math.max(closed - launched, 0) / 1000)}`;
}

export function gateSlots(gates: Pick<Gates, 'capacity' | 'active'>): readonly GateSlot[] {
  const n = Math.max(gates.capacity, gates.active.length, 0);
  return Array.from({ length: n }, (_, i) => {
    const gate = gates.active[i];
    return gate ? ({ kind: 'occupied', gate } as const) : ({ kind: 'empty' } as const);
  });
}

// ---------------------------------------------------------------------
// The CONDUCTOR block's readings. Each is a tone + one line, pure, so
// "what does a silent conductor look like" is a test, not a screenshot.
// ---------------------------------------------------------------------

export type Reading = Readonly<{ tone: 'ok' | 'warn' | 'err' | 'muted'; text: string }>;

/** Liveness, against the conductor's OWN declared heartbeat. Silence is
 *  an error; no record is unknown (warn — worth a look, not an outage
 *  claim); no block at all is an older server, and says so. */
export function conductorReading(c: ConductorHealth | null): Reading {
  if (!c) {
    return {
      tone: 'muted',
      text: 'no liveness reading — this server does not report the conductor',
    };
  }
  const every =
    c.expected_every_minutes !== null ? ` · expects every ${c.expected_every_minutes}m` : '';
  // Withheld by scope (bd506215): a refusal, said as one, in the neutral
  // tone. It was "no firing on record — liveness unknown" in warn, which
  // is an alarm's colour on the policy working. The declared heartbeat is
  // a registry fact every reader gets, so it stays.
  if (c.withheld !== null) return { tone: 'muted', text: `${NOT_IN_SCOPE}${every}` };
  if (c.silent) {
    const since =
      c.silent_for_minutes !== null
        ? `${c.silent_for_minutes}m since it last fired`
        : 'past its declared heartbeat';
    return { tone: 'err', text: `SILENT — ${since}${every}` };
  }
  if (c.silent_for_minutes !== null) {
    return { tone: 'ok', text: `last seen ${c.silent_for_minutes}m ago${every}` };
  }
  if (c.last_seen !== null) return { tone: 'muted', text: `last seen ${c.last_seen}${every}` };
  return { tone: 'warn', text: 'no firing on record — liveness unknown' };
}

/** The last verb the conductor ran and how that went. A conductor that
 *  is running but FAILING every pass looks identical to a healthy one
 *  unless the exit code is on the surface. */
export function lastVerbReading(c: ConductorHealth | null): Reading {
  if (c?.withheld) return { tone: 'muted', text: NOT_IN_SCOPE };
  if (!c || c.last_verb === null) return { tone: 'muted', text: 'no verb on record' };
  if (c.last_rc === null) return { tone: 'muted', text: `${c.last_verb} · rc unknown` };
  if (c.last_rc === 0) return { tone: 'ok', text: `${c.last_verb} · rc 0` };
  return { tone: 'err', text: `${c.last_verb} · rc ${c.last_rc} — the last pass failed` };
}

/** An RFC3339 stamp as the clock time it names, `HH:MM UTC` — the
 *  registry's own `at_times` idiom — or null when absent or unparseable. */
export function clockText(stamp: string | null): string | null {
  if (!stamp) return null;
  const ms = Date.parse(stamp);
  if (Number.isNaN(ms)) return null;
  const d = new Date(ms);
  const hh = String(d.getUTCHours()).padStart(2, '0');
  const mm = String(d.getUTCMinutes()).padStart(2, '0');
  return `${hh}:${mm} UTC`;
}

/** The "boards" row: the hold in force as the primary line, the "next"
 *  sentence beneath it, the last board as a clock time. */
export type BoardHoldView = Readonly<{
  /** `held: <why>` in the row's plain colour (`tone: null`) — a hold is
   *  the protocol working, not an alarm; "boards on the next tick" in
   *  ok; a no-depth-rule line muted. */
  primary: Readonly<{ tone: Reading['tone'] | null; text: string }>;
  next: string | null;
  /** The last board as a clock time, `not read` when the server could
   *  not read the firing, or null when it has never boarded. A bare
   *  absence would render as "never boarded", which is the server's old
   *  permissive answer moved into the page. */
  lastBoard: string | null;
}>;

/** Why the dock is not boarding right now, from the server's own hold.
 *  Null when the server sent none (an older build): the page then keeps
 *  stating the rule, and never says "boards on the next tick" on its
 *  own authority. Every line is the server's sentence — the depth rule
 *  has no clock, so nothing here is a time of day. */
export function boardHold(b: BoardingPredicate): BoardHoldView | null {
  // Any input the server could not read makes this row a NON-READING, and
  // a non-reading is never painted as health — not green, and not the
  // plain colour a working hold wears. The server's own sentences already
  // say which input; this is the lens agreeing with them.
  //
  // A WITHHELD firing (d0058c92) is no reading either, so it is muted
  // too — the neutral tone, not trouble — and its last board says the
  // refusal, never "not read", a failure's words (bd506215).
  const unread =
    b.cadence_reading === 'unread' ||
    b.last_board_reading === 'unread' ||
    b.last_board_reading === 'withheld' ||
    b.dock_depth === null;
  const lastBoard =
    b.last_board_reading === 'unread'
      ? 'not read'
      : b.last_board_reading === 'withheld'
        ? NOT_IN_SCOPE
        : clockText(b.last_board_at);
  if (b.held_because !== null) {
    // A board in progress is the dock working, not held: the server's
    // sentence stands alone (5b392fd4).
    return {
      primary: {
        tone: unread ? 'muted' : null,
        text: b.board_in_progress ? b.held_because : `held: ${b.held_because}`,
      },
      next: b.next_board,
      lastBoard,
    };
  }
  if (b.next_board !== null) {
    // An unread input is never `ok`. The server's sentence already says
    // "cannot say", and painting it green is the same defect in the lens
    // — the conductor lamp's "no reading" posture applies here too.
    const known = b.dock_threshold !== null && !unread;
    return {
      primary: { tone: known ? 'ok' : 'muted', text: b.next_board },
      next: null,
      lastBoard,
    };
  }
  return null;
}

/** Elapsed since an RFC3339 stamp, in the `journeyText` idiom. An absent
 *  or unparseable stamp is `null` — no number rather than a fabricated
 *  zero. */
export function elapsedText(since: string | null | undefined, nowMs: number): string | null {
  if (!since) return null;
  const started = Date.parse(since);
  if (Number.isNaN(started)) return null;
  return journeyText(Math.max(nowMs - started, 0) / 1000);
}

/** The ETA as a chip: the median remaining time with the measured
 *  10th–90th band beside it, or a stated refusal.
 *
 *  ALWAYS A BAND, never a bare number. Measured 2026-09-10 over 143
 *  arrivals, the spread WITHIN a single car count ran 770s to 4,274s
 *  while the medians between car counts differed by 10% — so the
 *  variation an operator needs to see is the spread, and a point
 *  estimate would read as a promise the pipeline never made.
 *
 *  An overdue train stops counting down and says so, in an alarm tone: a
 *  state past its own measured threshold must LOOK past it, not render
 *  like a healthy transit (CLAUDE.md §Diagnosis). */
export function etaReading(eta: TrainEta): Reading {
  if (eta.kind === 'unknown') return { tone: 'muted', text: 'no ETA' };
  if (eta.overdue) {
    const slowest = journeyText(eta.remaining_high_seconds);
    return {
      tone: 'err',
      text: `overdue — past the slowest of ${eta.sample_size} measured (${slowest})`,
    };
  }
  const band = `${journeyText(eta.remaining_low_seconds)}–${journeyText(eta.remaining_high_seconds)}`;
  return { tone: 'ok', text: `~${journeyText(eta.remaining_seconds)} left (${band})` };
}

/** The long form, for a tooltip: WHICH LEG the figure covers and what it
 *  was measured from — or, with no estimate, the reason in full. The leg
 *  is load-bearing: board→arrival and merge→arrival are materially
 *  different lengths, and a reader guessing which one they are looking at
 *  has no estimate at all. */
export function etaDetail(eta: TrainEta): string {
  if (eta.kind === 'unknown') return eta.reason;
  return `${eta.leg} — ${eta.basis}`;
}
