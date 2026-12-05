// The yard floor — every change as a wagon you can follow.
//
// David approved the rail-map redesign of the Train Yard (2026-09-08)
// with two ideas, both required: a car is a persistent token that
// keeps its identity through every station and SLIDES when its state
// changes, and the page looks like a rail yard — approach siding, gate
// sheds up a branch line, the dock and garage sidings, one mainline
// with semaphore signals, an arrivals yard. This module is the PURE
// half: from the two read models the page already polls (the server's
// `YardStatus` and the client board's `YardState`) it derives a `Scene`
// — where every wagon stands, which bay is busy, how far along the
// line each locomotive is, the order the departure board reads, and
// what each machine's label says. The Svelte map only draws it.
//
// Identity is the whole point. A wagon's id is the car's packet id
// wherever the page can name the car behind a branch (`YardState.cars`
// carries every open car), so the same keyed node moves from the gate
// bay to the dock to the train; only a branch with no car falls back
// to the gate-run or publish-request packet that names it. One branch,
// one wagon: a parked car whose re-gate is running stands in the bay,
// not on the dock and in the bay at once.
//
// Nothing here is invented. Every status line is a fact one of the two
// read models already states; the one number without a server reading
// (how long a gate usually takes) is a named constant, not a policy
// this page pretends to know.

import { formatDate } from '@boss/web-kit/ui/date';
import type { ClusterMachine, RunnerMachine } from './yard-machines';
import { standingNote } from '../../jobs/position';
import { NOT_IN_SCOPE } from '../../policy/withheld';
export type { ClusterMachine, RunnerMachine } from './yard-machines';
import {
  DELIVERY_CHANNELS,
  approach,
  failedChecks,
  redTrainsPhrase,
  stampAt,
  troubleLabel,
  type CarRow,
  type DeliveryChannel,
  type JobLite,
  type TrainRow,
  type WithSteps,
  type YardState,
} from './yard';
import {
  flakeLabel,
  flakeTally,
  inspectionShed,
  runAt,
  shedCounts,
  shedLabel,
  shedLamp,
  shedStatus,
  shedTone,
  type FlakeCount,
  type ShedCounts,
  type ShedPlace,
} from './yard-shed';
import {
  blockLabel,
  clockText,
  elapsedText,
  bayTimes,
  gateSlots,
  journeyText,
  queueLabel,
  gateSupervisionLabel,
  type ConductorHealth,
  type QueuedGate,
  type YardStatus,
} from './yard-status';

// ---------------------------------------------------------------------
// The scene.
// ---------------------------------------------------------------------

/** The mainline's stages, left to right. A locomotive's `stage` indexes
 *  this; a signal stands at each.
 *
 *  `proven` is the ONE stage no locomotive reaches: a train's furthest
 *  stage is `arrived`, and proving is per CAR, downstream of every train
 *  (see [`PROVEN_STAGE`] and the inspection shed in yard-shed.ts). It is
 *  on the line because the journey ends there and the page has always
 *  said so — the floor just did not draw it. */
export const STAGES = ['PR', 'CI', 'merge', 'deploy', 'converge', 'arrived', 'proven'] as const;

/** The index of the stage the inspection shed lights, not a locomotive. */
export const PROVEN_STAGE = STAGES.length - 1;

export type Station =
  | 'approach'
  /** Waiting for a gate bay — the queue lane feeding the sheds. */
  | 'gate-queue'
  | 'gate'
  | 'limbo'
  | 'dock'
  | 'garage'
  | 'train'
  /** Landed — on one of the four sidings, named by the wagon's `siding`. */
  | 'arrivals'
  /** Withdrawn: the car's `abandoned` terminal completed. The third
   *  terminal track (design c6bd173e); struck and left-behind are dock
   *  badges, not a station. */
  | 'cancelled'
  /** Landed, carrying a probe, not yet stamped `proven`. */
  | 'inspection-shed'
  /** Landed, settled only by an event no probe can run. */
  | 'siding-event'
  /** Landed, carrying no probe at all. */
  | 'siding-no-probe';
export type Tone = 'ok' | 'warn' | 'red' | 'static';
export type Lamp = 'ok' | 'working' | 'warn' | 'err' | 'off';
export type Signal = 'ok' | 'now' | 'err' | 'off';

/** What the shed has to show on a wagon: the probe command and the
 *  string it must print, both straight off the car's packet. */
export type ShedProbe = Readonly<{ command: string; expect: string | null }>;

export type Wagon = Readonly<{
  /** The packet id — the car's wherever one is known (see the module
   *  comment), else the gate-run / publish-request the row names. Stable
   *  across polls, which is what makes a station change a slide. */
  id: string;
  /** The short name painted on the wagon, ≤ 11 chars, from the branch. */
  tag: string;
  title: string;
  branch: string;
  head: string | null;
  /** Protocol kind, for the packet hue the rest of the app uses. */
  kind: string;
  sim: boolean;
  station: Station;
  /** Position within the station: the bay index, the dock slot, the
   *  place in the consist, the place along its arrivals siding. */
  slot: number;
  /** Which arrivals siding — the car's delivery channel. Present only on
   *  a wagon in `arrivals`; `slot` counts along this siding. */
  siding?: DeliveryChannel;
  trainId: string | null;
  tone: Tone;
  lamp: Lamp;
  /** One line: what the wagon is doing, in the read model's words. */
  status: string;
  /** The probe a wagon IN THE INSPECTION SHED must pass: the command the
   *  forge runs and the string it has to print. Absent on every wagon
   *  standing anywhere else — the shed is the only place the floor makes
   *  this claim. */
  probe?: ShedProbe | null;
  /** The event prose on a wagon standing on the event siding; absent
   *  elsewhere. */
  event?: string | null;
  /** WHY a wagon IN THE GARAGE is there: the line its failed check
   *  failed on, as the server reads it off the receipt (6730dccb). The
   *  status line carries it too; this is the whole line for the
   *  tooltip. Absent everywhere else, and on a garaged wagon whose
   *  receipt carries no excerpt. */
  why?: string | null;
  /** When it reached this station — an RFC3339 instant or a bare date,
   *  whichever the record carries; null when it carries none. */
  since: string | null;
}>;

export type Loco = Readonly<{
  id: string;
  /** The PR number, read off the forge URL; null before the PR opens. */
  n: number | null;
  title: string;
  /** Index into `STAGES`. */
  stage: number;
  /** 0–1 within the stage, from the board's ETA leg where it has a
   *  reading (CI, deploying); 0 where nothing honest positions it. */
  progress: number;
  /** Why it is not moving — the server's block first, else the board's
   *  trouble badge; null when it is simply moving. */
  blocked: string | null;
  /** How this train ships — the heaviest of its cars' channels, from the
   *  server row (the conductor's stamp at board, cffef553). Named on the
   *  locomotive as '<channel> train'; null — nothing drawn — for a train
   *  boarded before the stamp, or with no server row. */
  channel: DeliveryChannel | null;
  /** Wagon ids aboard, in consist order. */
  cars: readonly string[];
}>;

export type Bay = Readonly<{
  index: number;
  busy: boolean;
  branch: string | null;
  packetId: string | null;
  /** The wagon standing in this bay (the car's id when known). */
  wagonId: string | null;
  /** Its nameplate — the same tag the wagon wears, unique on the floor. */
  tag: string | null;
  since: string | null;
  elapsed: string | null;
  stale: boolean;
  /** Queued for, running for, and the median running time, in the
   *  server's reading (`bayTimes`) — null from an older server, which
   *  carries only the packet's age (backlog 4d088a7e). */
  times: string | null;
  /** When its Job was created, when the server recorded it. */
  launchedAt: string | null;
  /** The server's word that this run is RUNNING past twice the median. */
  troubled: boolean;
  /** Running time over the measured median (the runner's usual when
   *  nothing is measured), 0–1 — the shed's bar. */
  progress: number;
}>;

export type BoardRow = Readonly<{
  id: string;
  where: string;
  landed: boolean;
}>;

export type ConductorMachine = Readonly<{
  lamp: Lamp;
  silent: boolean;
  lastSeen: string | null;
  /** last_seen + the conductor's own declared heartbeat, RFC3339. */
  nextTick: string | null;
  label: string;
}>;

/** What the page reads from OUTSIDE the two yard read models: the
 *  deploy-runner shed (the converge ops-requests) and the cluster tower
 *  (/api/jobs/health) — both derived in yard-machines.ts and fed in.
 *  `NO_FEEDS` before the first read: the map draws both dark and says
 *  "no reading", never idle.
 *
 *  `probes` is the SAME ops-request rows the runner machine is derived
 *  from, handed over raw so the inspection shed can find the
 *  `run-car-probe` request the arrival rule filed for each car. One
 *  fetch, two readers; `null` until that fetch lands, which the shed
 *  reports as "no probe run in the packets read" rather than as "no
 *  request was filed". */
export type Feeds = Readonly<{
  runner: RunnerMachine;
  cluster: ClusterMachine;
  probes: readonly JobLite[] | null;
}>;
export const NO_FEEDS: Feeds = { runner: { kind: 'unknown' }, cluster: { kind: 'unknown' }, probes: null };

export type Machines = Readonly<{
  approach: Readonly<{ label: string; stranded: number; publishing: number; held: number }>;
  /** The queue lane feeding the gate bays. Neutral by construction: a
   *  queue is the system working to its bound, not an alarm. */
  queue: Readonly<{ label: string; count: number }>;
  dock: Readonly<{
    label: string;
    /** Cars that can board — held ones excluded, since the conductor
     *  will not take them. */
    parked: number;
    /** Cars standing on the dock that CANNOT board, held by an operator.
     *  Not the boarding hold below: that is why the dock is not
     *  departing, this is how many cars a person has to release. */
    heldCars: number;
    /** Why the dock is not departing, in the server's words — null while
     *  a board is in progress, which is work, not a hold (5b392fd4). */
    held: string | null;
    next: string | null;
    cooldownMinutes: number | null;
    lamp: Lamp;
  }>;
  garage: Readonly<{ label: string; count: number }>;
  arrivals: Readonly<{ label: string; landed: number }>;
  /** The cancelled siding: how many withdrawn cars stand on it. */
  cancelled: Readonly<{ label: string; count: number }>;
  /** The inspection shed and its two sidings — the counts are the three
   *  places; `failed` is how many of the inspected cars have a failing
   *  probe run on record, and `notYet` how many said "not yet" (exit
   *  75) — early, not wrong, and not red. */
  inspection: ShedCounts & Readonly<{
    label: string;
    /** Reds that were flakes, by check — a green after a red at the
     *  same head, read off the gate-runs the page holds (yard-shed.ts
     *  `flakeTally`, backlog 36cc4913). The shed's line for it is
     *  `flakeLabel`, a stated none when empty. */
    flakes: readonly FlakeCount[];
    flakeLabel: string;
  }>;
  conductor: ConductorMachine;
  runner: RunnerMachine;
  cluster: ClusterMachine;
}>;

export type Scene = Readonly<{
  /** The server's clock when the status served, else the local one. */
  now: string;
  wagons: readonly Wagon[];
  locos: readonly Loco[];
  bays: readonly Bay[];
  /** One lamp per stage, lit by the lead locomotive. */
  signals: readonly Signal[];
  boardRows: readonly BoardRow[];
  machines: Machines;
}>;

// ---------------------------------------------------------------------
// Small readers.
// ---------------------------------------------------------------------

const TAG_MAX = 11;

/** Words that carry no identity on a wagon's nameplate. */
const FILLER = new Set([
  'the', 'a', 'an', 'of', 'its', 'is', 'not', 'does', 'do', 'on', 'to', 'in', 'and',
  'has', 'have', 'over', 'with', 'for', 'by', 'at', 'that', 'this', 'it',
]);

/** The short name painted on a wagon: the branch minus its `feat/` /
 *  `fix/` / `docs/` prefix and its filler words, then the first word
 *  plus each following word that still fits in eleven characters, at
 *  most three words. A first word longer than eleven is cut. Pure and
 *  deterministic: the same branch always paints the same nameplate. */
/** The wagon a TRAIN's gate-run is drawn as in a bay or the queue:
 *  the train's id, the `train gate` tag and its own kind — read off the
 *  server's `train` on the row (128b5496), never off the branch name.
 *  Null for a car's gate, which is drawn as before. */
export function trainGateOf(g: Readonly<{ branch: string; train?: string | null }>): Readonly<{
  trainId: string;
  tag: string;
  title: string;
  kind: 'train-gate';
}> | null {
  const t = g.train;
  if (typeof t !== 'string' || t === '') return null;
  return {
    trainId: t,
    tag: 'train gate',
    title: `train gate — testing train ${t.slice(0, 8)} (${g.branch})`,
    kind: 'train-gate',
  };
}

export function wagonTag(branch: string): string {
  const words = tagWords(branch);
  const first = words[0];
  if (first === undefined) return '';
  let tag = first.slice(0, TAG_MAX);
  let used = 1;
  for (const w of words.slice(1)) {
    if (used >= 3) break;
    const next = `${tag}-${w}`;
    if (next.length > TAG_MAX) continue;
    tag = next;
    used += 1;
  }
  return tag;
}

/** The words of a branch that carry identity: the prefix and the
 *  filler dropped, or every word when nothing else is left. */
function tagWords(branch: string): readonly string[] {
  const bare = branch.replace(/^[^/]+\//, '');
  const all = bare.split(/[-_./]+/).filter(w => w !== '');
  const kept = all.filter(w => !FILLER.has(w.toLowerCase()));
  return kept.length > 0 ? kept : all;
}

/** The nameplates a branch can wear when its base tag is already
 *  taken, in the order they are tried: the first word cut to make room
 *  for each later word in turn — `conduc-says`, `con-honours` — so two
 *  branches that share a first word part on their second. A later word
 *  too long to leave three letters of the first is itself cut. */
function tagCandidates(branch: string): readonly string[] {
  const words = tagWords(branch);
  const first = words[0];
  if (first === undefined) return [''];
  const base = wagonTag(branch);
  const rest = words.slice(1).map(w => {
    const room = TAG_MAX - 1 - w.length;
    return room >= 3 ? `${first.slice(0, room)}-${w}` : `${first.slice(0, 3)}-${w.slice(0, TAG_MAX - 4)}`;
  });
  return [base, ...rest.filter(c => c !== base)];
}

/** One nameplate per branch, unique across the floor. On 2026-09-08
 *  `feat/the-conductor-says-why-it-is-not-boarding` and
 *  `feat/the-conductor-honours-a-cancel-request` both painted
 *  `conductor`. A base tag two branches share is replaced, for EVERY
 *  branch in the clash, by that branch's first free candidate, taken
 *  in branch order — so the same floor always paints the same names,
 *  and no clashing branch keeps the ambiguous base. Uncontested bases
 *  are settled first so a replacement never takes one. */
export function uniqueTags(branches: readonly string[]): ReadonlyMap<string, string> {
  const byBase = [...new Set(branches)].sort().reduce<Map<string, string[]>>((m, b) => {
    const base = wagonTag(b);
    return m.set(base, [...(m.get(base) ?? []), b]);
  }, new Map());
  const taken = new Set<string>();
  const out = new Map<string, string>();
  for (const [base, bs] of byBase) {
    const only = bs.length === 1 ? bs[0] : undefined;
    if (only !== undefined) {
      out.set(only, base);
      taken.add(base);
    }
  }
  for (const [base, bs] of byBase) {
    if (bs.length === 1) continue;
    for (const b of bs) {
      const candidates = tagCandidates(b);
      const pick = candidates.slice(1).find(c => !taken.has(c)) ?? candidates.find(c => !taken.has(c)) ?? base;
      out.set(b, pick);
      taken.add(pick);
    }
  }
  return out;
}

/** The PR number at the end of a forge URL (`/pulls/259`, `/pull/12`). */
export function prNumber(url: string | null | undefined): number | null {
  if (!url) return null;
  const m = /\/pulls?\/(\d+)\/?$/.exec(url);
  return m ? Number(m[1]) : null;
}

/** The conductor titles a train with its boarding minute in UTC —
 *  `PR train 2026-09-07 23:37`. Read as an instant; null when the
 *  title carries none. */
export function boardedAtFromTitle(title: string): string | null {
  const m = /(\d{4}-\d{2}-\d{2}) (\d{2}:\d{2})/.exec(title);
  return m ? `${m[1]}T${m[2]}:00.000Z` : null;
}

const isInstant = (s: string): boolean => s.includes('T');

/** A "since" for the board: an instant reads as elapsed (`15m`, `1.2h`),
 *  a bare date as the date, nothing as a dash — never an elapsed time
 *  invented from a day-granular stamp. */
export function sinceText(since: string | null | undefined, nowMs: number): string {
  if (!since) return '—';
  if (isInstant(since)) return elapsedText(since, nowMs) ?? '—';
  return formatDate(since);
}

/** How long a full gate usually takes — the runner's measured ~12 min
 *  (fmt · clippy · locomotive · web · test). The shed's progress bar
 *  runs over this; it is a drawing scale, not a threshold. The server's
 *  `stale` flag is the alarm. */
export const GATE_USUAL_MINUTES = 12;

/** The strike count a dock wagon appends to its status — empty for a
 *  clean car, so the clean sentence is unchanged (2bb0d014, 2026-09-14).
 *  Read after train #361: a car one red train had released stood on the
 *  dock indistinguishable from a clean one, and the first the operator
 *  heard was the hold at the second. The words are the card's
 *  (`redTrainsPhrase`, d6e53a35), so My Day and the floor cannot name
 *  one count two ways; only the ` · ` join is the wagon's own. */
const redTrainsSuffix = (n: number | undefined): string => {
  const phrase = redTrainsPhrase(n);
  return phrase ? ` · ${phrase}` : '';
};

/** An operator's hold marker often opens with its own "held:" — the
 *  wagon already says held, so the reason is what follows it. */
const holdReason = (hold: string | null): string =>
  (hold ?? 'no reason recorded').replace(/^held:\s*/i, '');

const shortSha = (v: unknown): string | null =>
  typeof v === 'string' && /^[0-9a-f]{7,40}$/i.test(v) ? v.slice(0, 7) : null;

/** How many landed wagons the map draws PER SIDING before a "+N more"
 *  plate. On 2026-09-08 eleven landed cars in two columns outgrew the
 *  map; since the sidings (c6bd173e) a siding is one row, this many
 *  wagons long, and a full software siding hides no data wagon. */
export const ARRIVALS_DRAWN = 6;

/** The wagons the map draws: everything in flight, and the newest
 *  `ARRIVALS_DRAWN` landed on each siding; `hidden` is how many landed
 *  wagons the plates stand for. The departure board lists them all. */
export function drawnWagons(wagons: readonly Wagon[]): Readonly<{ drawn: readonly Wagon[]; hidden: number }> {
  const drawn = wagons.filter(w => w.station !== 'arrivals' || w.slot < ARRIVALS_DRAWN);
  return { drawn, hidden: wagons.length - drawn.length };
}

// ---------------------------------------------------------------------
// The selection — one string the map, the board and the alerts speak.
// ---------------------------------------------------------------------

export type Selection =
  | Readonly<{ kind: 'car'; id: string }>
  | Readonly<{ kind: 'train'; id: string }>
  | Readonly<{ kind: 'bay'; index: number }>
  | Readonly<{ kind: 'track' }>
  | Readonly<{ kind: 'dock' }>
  | Readonly<{ kind: 'garage' }>
  | Readonly<{ kind: 'approach' }>
  | Readonly<{ kind: 'gate-queue' }>
  | Readonly<{ kind: 'arrivals' }>
  | Readonly<{ kind: 'cancelled' }>
  /** The inspection shed and its two sidings, selected as one area. */
  | Readonly<{ kind: 'inspection-shed' }>
  | Readonly<{ kind: 'conductor' }>
  | Readonly<{ kind: 'runner' }>
  | Readonly<{ kind: 'cluster' }>;

const PLAIN_SELECTIONS = [
  'track', 'dock', 'garage', 'approach', 'gate-queue', 'arrivals', 'cancelled', 'inspection-shed', 'conductor', 'runner', 'cluster',
] as const;
type PlainSelection = (typeof PLAIN_SELECTIONS)[number];

/** The selection as the floor's page hands it up to the region map
 *  (design fe77a1d2, car 2): the key it holds, and the one function
 *  that changes it — which also loads the selected packet, so a click
 *  on the map and a click on the board are the same act. */
export type FloorSelection = Readonly<{ selected: string; select: (key: string) => void }>;

/** `car:<id>` / `train:<id>` / `bay:<n>` / a machine name → the
 *  selection. Anything else falls back to the track: a key from a
 *  future map must not throw the page. */
export function parseSelection(key: string): Selection {
  if (key.startsWith('car:')) return { kind: 'car', id: key.slice(4) };
  if (key.startsWith('train:')) return { kind: 'train', id: key.slice(6) };
  if (key.startsWith('bay:')) {
    const n = Number(key.slice(4));
    return Number.isInteger(n) && n >= 0 ? { kind: 'bay', index: n } : { kind: 'track' };
  }
  return (PLAIN_SELECTIONS as readonly string[]).includes(key)
    ? { kind: key as PlainSelection }
    : { kind: 'track' };
}

// ---------------------------------------------------------------------
// A packet's journey — its completed steps, with the gate receipt.
// ---------------------------------------------------------------------

export type JourneyStop = Readonly<{
  lamp: Lamp;
  what: string;
  when: string | null;
  note: string | null;
}>;

/** The receipt a gate step carries, as one line: verdict · head · what failed. */
function receiptNote(md: Record<string, unknown> | null | undefined): Readonly<{
  note: string;
  verdict: string;
}> | null {
  const raw = md?.receipt;
  if (typeof raw !== 'string') return null;
  try {
    const r = JSON.parse(raw) as { verdict?: unknown; head?: unknown };
    const verdict = typeof r.verdict === 'string' ? r.verdict : 'unknown';
    const head = shortSha(r.head);
    const fails = failedChecks(r);
    const parts = [verdict, ...(head ? [head] : []), ...(fails.length > 0 ? [fails.join(', ')] : [])];
    return { note: parts.join(' · '), verdict };
  } catch {
    return null;
  }
}

/** Every step the packet has completed or is at, as stops: a completed
 *  step with its stamp, the step under way pulsing, the gate step
 *  carrying its receipt (red when the receipt was). Pending and skipped
 *  steps are not stops — they have not happened. Data-keyed: nothing
 *  here knows a protocol, only step statuses and a `receipt` key. */
export function journeyStops(job: WithSteps | null): readonly JourneyStop[] {
  if (!job) return [];
  return (job.steps ?? []).flatMap((s): JourneyStop[] => {
    if (s.status === 'completed') {
      const receipt = receiptNote(s.metadata);
      const lamp: Lamp =
        receipt === null ? 'ok'
          : receipt.verdict === 'green' ? 'ok'
          // `lost` is silence and `refused` is a component declining
          // out loud; neither judged the tree, so neither is a red
          // stop the author has something to fix (ff5b9634).
          : receipt.verdict === 'lost' || receipt.verdict === 'refused' ? 'warn'
          : 'err';
      return [{ lamp, what: s.title, when: stampAt(s), note: receipt?.note ?? null }];
    }
    // The step it stands at carries its status beside its title, in
    // the server's words (`boss_jobs::yard::standing_at`, spelled once
    // for the web as `standingNote` and pinned to it — 3102fe7a): titles
    // are perfect-tense by convention, and `DEPARTED — merged into main`
    // beside a pulsing lamp was read as done while main had not moved
    // (train 47391bfc, 2026-09-23; 648a68a9).
    if (s.status === 'active' || s.status === 'ready') {
      return [{ lamp: 'working', what: s.title, when: null, note: standingNote(s.status) }];
    }
    return [];
  });
}

// ---------------------------------------------------------------------
// The scene, derived.
// ---------------------------------------------------------------------

const STATION_RANK: Readonly<Record<Station, number>> = {
  approach: 0,
  'gate-queue': 1,
  gate: 2,
  limbo: 3,
  dock: 4,
  garage: 5,
  train: 6,
  arrivals: 7,
  // Downstream of arrival: the shed and its sidings are the last thing
  // on the line, so they read last on the board.
  'inspection-shed': 8,
  'siding-event': 9,
  'siding-no-probe': 10,
  // Never on the board (see `boardRows`); ranked so the record is total.
  cancelled: 11,
};

function stageOf(t: TrainRow): number {
  switch (t.status) {
    case 'BOARDING':
      return 0;
    case 'BOARDED':
      return t.lamp === 'green' ? 2 : 1;
    case 'DEPARTED':
      return 3;
    case 'CONVERGING':
      return 4;
    case 'ARRIVED':
      return 5;
  }
}

/** The ETA leg positions the locomotive only where the leg IS the
 *  stage: CI (the board→merge leg under way) and deploying (the
 *  merge→converge leg). Awaiting merge sits at the merge signal — a green
 *  lamp says nothing about how close the merge is — and converging shows
 *  an elapsed, never a projection, so it sits at its signal too. */
function progressOf(t: TrainRow, stage: number): number {
  if (t.eta.kind !== 'eta') return 0;
  return stage === 1 || stage === 3 ? t.eta.progress : 0;
}

const DAY_MS = 24 * 60 * 60 * 1000;

/** The lane's own line: how many wait, and what the FRONT of the line
 *  expects — the number an operator actually wants, since everyone
 *  behind it waits at least that long. "clear" when nobody waits; the
 *  count alone when the server measured no gate to estimate from. */
function queueLaneLabel(queue: readonly QueuedGate[], trainsFirst = 0): string {
  const front = queue[0];
  const count = queue.length + trainsFirst;
  if (count === 0) return 'clear';
  const waiting = `${count} waiting`;
  // A train at the head takes the next bay, so the front RUN's estimate
  // no longer names the next departure: the line says who goes first.
  if (trainsFirst > 0) return `train first · ${waiting}`;
  if (front && front.position <= 0) return `position unknown · ${waiting}`;
  if (!front || front.estimated_wait_seconds === null) return waiting;
  return front.estimated_wait_seconds === 0
    ? `${waiting} · a bay is free now`
    : `${waiting} · next ~${journeyText(front.estimated_wait_seconds)}`;
}

function conductorMachine(c: ConductorHealth | null): ConductorMachine {
  if (!c) return { lamp: 'off', silent: false, lastSeen: null, nextTick: null, label: 'no reading' };
  // Withheld by scope (backlog bd506215): unlit and said as the refusal.
  // It fell through to the warn lamp's "no firing on record" until then.
  if (c.withheld !== null) return { lamp: 'off', silent: false, lastSeen: null, nextTick: null, label: NOT_IN_SCOPE };
  if (c.silent) {
    const since =
      c.silent_for_minutes !== null
        ? `${c.silent_for_minutes}m since it last fired`
        : 'past its declared heartbeat';
    return { lamp: 'err', silent: true, lastSeen: c.last_seen, nextTick: null, label: `SILENT · ${since}` };
  }
  const lastMs = c.last_seen !== null ? Date.parse(c.last_seen) : Number.NaN;
  const nextTick =
    !Number.isNaN(lastMs) && c.expected_every_minutes !== null
      ? new Date(lastMs + c.expected_every_minutes * 60_000).toISOString()
      : null;
  const clock = clockText(nextTick);
  const label =
    clock !== null
      ? `next tick ≤ ${clock}`
      : c.silent_for_minutes !== null
        ? `last seen ${c.silent_for_minutes}m ago`
        : 'no firing on record';
  return { lamp: c.last_seen !== null ? 'ok' : 'warn', silent: false, lastSeen: c.last_seen, nextTick, label };
}

/** The floor, from the two read models the page already holds. Pure:
 *  same inputs, same scene. `status` is null when the status endpoint
 *  has not served — then there are no bays (unknown, not zero) and the
 *  machines say so. */
export function scene(yard: YardState, status: YardStatus | null, nowMs: number, feeds: Feeds = NO_FEEDS): Scene {
  const carByBranch = new Map(yard.cars.map(c => [c.branch, c]));
  // The approach lane: the publish dock's rows plus the server's verdict
  // lanes (stranded / held / garage / limbo). Composed here because this
  // is where both read models are held — and composed by ONE function,
  // which is what keeps "is this gate-run spent?" a single answer rather
  // than a client re-derivation that drifts (see `approach` in yard.ts).
  const approachRows = approach(yard.publishing, status);
  // Every branch that can stand on the floor names its wagon once.
  const tags = uniqueTags([
    ...yard.cars.map(c => c.branch),
    ...yard.dock.map(c => c.branch),
    // Held cars stand on the floor too, and may not be in the client
    // dock at all once the station row stops listing them.
    ...(status?.held_cars ?? []).map(h => h.branch ?? ''),
    ...yard.inFlight.flatMap(t => t.cars.map(c => c.branch)),
    ...yard.arrivals.flatMap(t => t.cars.map(c => c.branch)),
    // The shed and its sidings — named here too, not only via the open
    // cars, so a nameplate does not depend on which list found the car.
    ...yard.awaitingProof.map(c => c.branch),
    ...(status?.gates.active ?? []).map(g => g.branch),
    ...(status?.gates.queued ?? []).map(g => g.branch),
    // Every approach row — which now includes every garaged and
    // gate-exit branch, since those lanes ARE the approach.
    ...approachRows.map(r => r.branch),
  ]);
  const tagOf = (branch: string): string => tags.get(branch) ?? wagonTag(branch);
  const claimedIds = new Set<string>();
  const claimedBranches = new Set<string>();
  const wagons: Wagon[] = [];
  const place = (w: Wagon): void => {
    wagons.push(w);
    claimedIds.add(w.id);
    if (w.branch !== '') claimedBranches.add(w.branch);
  };
  const base = (c: CarRow) => ({
    tag: tagOf(c.branch),
    title: c.title,
    branch: c.branch,
    head: c.head,
    kind: c.kind,
    sim: c.sim,
  });

  // EACH SIDING LANDS ON ITS OWN EVIDENCE (design c6bd173e, car 3 —
  // edae6e8b). The server judges every car of a merged train on ITS
  // channel's live evidence and sends the rows as `sidings`; the floor
  // joins them by car id and draws the judgement rather than "the train
  // arrived, so every car landed". No row — an older server, or a car
  // outside the server's window — reads as it did before the lane.
  const sidingOf = new Map((status?.sidings ?? []).map(r => [r.id, r]));

  // THE TRACK — open trains as locomotives, their cars coupled behind.
  const serverTrain = new Map((status?.trains ?? []).map(t => [t.id, t]));
  const locos: Loco[] = yard.inFlight.map(t => {
    const st = serverTrain.get(t.id) ?? null;
    const blocked = blockLabel(st?.block ?? null) ?? (t.trouble ? troubleLabel(t.trouble) : null);
    const stage = stageOf(t);
    return {
      id: t.id,
      n: prNumber(t.prUrl),
      title: t.title,
      stage,
      progress: progressOf(t, stage),
      blocked,
      channel: st?.channel ?? null,
      cars: t.cars.map(c => c.id),
    };
  });
  const locoName = (l: Loco): string => (l.n !== null ? `#${l.n}` : l.title);
  const locoById = new Map(locos.map(l => [l.id, l]));
  yard.inFlight.forEach(t => {
    const l = locoById.get(t.id);
    if (!l) return;
    // The server's boarded_at when it sends one, else the boarding
    // minute the conductor wrote into the title.
    const boardedAt = serverTrain.get(t.id)?.boarded_at ?? boardedAtFromTitle(t.title);
    t.cars.forEach((c, i) => {
      if (claimedIds.has(c.id)) return;
      // The EARLIER half of the claim: a car aboard a merged train whose
      // own evidence already exists (a config car's manifests apply in
      // the converge run that closes minutes before the image roll is
      // stamped) is live while its train is still converging. It stays
      // coupled — the consist is the train's — and its line says so.
      const landing = sidingOf.get(c.id)?.landing ?? null;
      const landed = !l.blocked && landing?.kind === 'landed' ? landing : null;
      place({
        id: c.id,
        ...base(c),
        station: 'train',
        slot: i,
        trainId: t.id,
        tone: l.blocked ? 'red' : 'ok',
        lamp: l.blocked ? 'err' : landed ? 'ok' : 'working',
        status: l.blocked
          ? `aboard ${locoName(l)} · blocked at ${STAGES[l.stage]}`
          : landed
            ? `aboard ${locoName(l)} · ${STAGES[l.stage]} · landed on ${c.deliveryChannel}: ${landed.evidence}`
            : `aboard ${locoName(l)} · ${STAGES[l.stage]}`,
        since: boardedAt,
      });
    });
  });

  // THE INSPECTION SHED AND ITS TWO SIDINGS — landed cars the log has
  // not stamped `proven` yet (yard-shed.ts). PLACED BEFORE THE ARRIVALS
  // STACK on purpose: a car in the shed has landed, so its train is in
  // the arrivals window and the stack would claim the same wagon. The
  // shed is downstream, so it takes the car and arrivals skips it —
  // one branch, one wagon. A car still aboard a moving train was claimed
  // by the track above and stays there: the shed never pulls a wagon
  // back off the line.
  const arrivedCar = new Map<string, Readonly<{ trainId: string; at: string | null }>>();
  yard.arrivals.forEach(t =>
    t.cars.forEach(c =>
      arrivedCar.set(c.id, { trainId: t.id, at: t.arrivedAt.at !== '' ? t.arrivedAt.at : null }),
    ),
  );
  const shed = inspectionShed(yard.awaitingProof, feeds.probes, nowMs);
  const shedSlot: Record<ShedPlace, number> = { 'inspection-shed': 0, 'siding-event': 0, 'siding-no-probe': 0 };
  shed.forEach(s => {
    if (claimedIds.has(s.car.id)) return;
    const arrival = arrivedCar.get(s.car.id) ?? null;
    place({
      id: s.car.id,
      ...base(s.car),
      station: s.place,
      slot: shedSlot[s.place]++,
      trainId: arrival?.trainId ?? null,
      tone: shedTone(s),
      lamp: shedLamp(s),
      status: shedStatus(s),
      // It entered the shed when its train arrived. Falls back to the
      // run's own instant when the train is outside the arrivals window,
      // and to nothing when neither is on record.
      since: arrival?.at ?? runAt(s.run),
      probe: s.probe !== null ? { command: s.probe, expect: s.expect } : null,
      event: s.event,
    });
  });
  const shedTally = shedCounts(shed);
  // The flake tally rides the shed machine: reds that went green at the
  // same head, by check, off the gate-run window the page already reads.
  const flakes = flakeTally(yard.packets.gateRuns);

  // THE ARRIVALS YARD — four sidings, one per delivery channel, landed
  // cars newest first along each. A car lands on the siding of its channel (design c6bd173e, car 1):
  // the wagon's `siding` is the car's `deliveryChannel`, stamped by the
  // gate, and its slot counts along that siding alone, so the map can
  // lay the four as rows. WHETHER it has landed is the server's siding
  // row (car 3): a car whose channel evidence has not arrived stands on
  // its siding CONVERGING — its train arrived, its change is not live —
  // with what it waits for named; a landed one carries its evidence.
  const landed = [...yard.arrivals].sort((a, b) => b.arrivedAt.ms - a.arrivedAt.ms);
  const sidingSlot = Object.fromEntries(DELIVERY_CHANNELS.map(ch => [ch, 0])) as Record<DeliveryChannel, number>;
  let landedRecently = 0;
  landed.forEach(t => {
    const recent = t.arrivedAt.ms > 0 && nowMs - t.arrivedAt.ms <= DAY_MS;
    t.cars.forEach(c => {
      if (claimedIds.has(c.id)) return;
      const landing = sidingOf.get(c.id)?.landing ?? null;
      // LEAVING THE SHED STAMPED. The `proven` step completing is the
      // one transition: the car drops out of `awaitingProof`, its
      // wagon leaves the shed, and it stands here reading `proven`
      // instead of `arrived`. Silence is `arrived` — a car outside the
      // window says nothing about its own proof.
      const proof = c.proof?.stamped ? 'proven' : 'arrived';
      const landedIn = t.mergeRef ? `landed in ${t.mergeRef}` : 'landed';
      const arrived = t.arrivedAt.at !== '' ? t.arrivedAt.at : null;
      const common = {
        id: c.id,
        ...base(c),
        station: 'arrivals' as const,
        siding: c.deliveryChannel,
        slot: sidingSlot[c.deliveryChannel]++,
        trainId: t.id,
      };
      if (landing?.kind === 'converging') {
        place({ ...common, tone: 'warn', lamp: 'working', status: `converging · awaiting ${landing.awaiting}`, since: arrived });
        return;
      }
      // Counted as landed only past this line: a converging wagon is on
      // its siding, not landed, and the arrivals label says how many
      // LANDED in the day.
      if (recent) landedRecently += 1;
      if (landing?.kind === 'landed') {
        place({ ...common, tone: 'ok', lamp: 'ok', status: `${landedIn} · ${landing.evidence} · ${proof}`, since: landing.at ?? arrived });
        return;
      }
      // Unread is not converging: the train arrived, and the row says
      // the channel's own evidence was not read — never that it is
      // missing.
      const unread = landing?.kind === 'unread' ? ` · ${c.deliveryChannel} evidence unread` : '';
      place({ ...common, tone: 'ok', lamp: 'ok', status: `${landedIn} · ${proof}${unread}`, since: arrived });
    });
  });

  // THE CANCELLED SIDING — withdrawn cars, newest first (yard.ts
  // `withdrawnCars`). A car already standing somewhere keeps that place:
  // one branch, one wagon, and a withdrawal is read off a closed packet
  // that nothing upstream should still be placing. Static, lamp off — a
  // withdrawal is settled, not wrong. A packet that names no branch
  // (the six on record were withdrawn before they had one) is named by
  // its short id, the way a car outside the window is.
  yard.withdrawn.forEach((w, i) => {
    if (claimedIds.has(w.car.id)) return;
    place({
      id: w.car.id,
      ...base(w.car),
      tag: w.car.branch !== '' ? tagOf(w.car.branch) : w.car.id.slice(0, 8),
      station: 'cancelled',
      slot: i,
      trainId: null,
      tone: 'static',
      lamp: 'off',
      status: 'withdrawn · abandoned',
      since: w.at,
    });
  });

  // THE GATE BAYS — the server's capacity, each empty or working a
  // branch. The wagon in a bay is the branch's car when the page can
  // name one; a re-gate of a parked car therefore stands HERE, once.
  const slots = status ? gateSlots(status.gates) : [];
  const bays: Bay[] = slots.map((s, i) => {
    if (s.kind !== 'occupied') {
      return { index: i, busy: false, branch: null, packetId: null, wagonId: null, tag: null, since: null, elapsed: null, stale: false, times: null, launchedAt: null, troubled: false, progress: 0 };
    }
    const g = s.gate;
    const car = carByBranch.get(g.branch);
    const id = car && !claimedIds.has(car.id) ? car.id : g.packet_id;
    // The RUN's age, from its Job, when the server read one — the
    // packet's age counts its wait in line too, and a gate queued 46
    // minutes and running 14 read "gating · 1h" here (backlog 4d088a7e).
    const running = g.running_seconds ?? null;
    const elapsed = running !== null ? journeyText(running) : sinceText(g.since, nowMs);
    const typical = status?.gates.typical_seconds ?? null;
    const times = running !== null ? bayTimes(g, typical) : null;
    const troubled = g.troubled === true;
    const startedMs = isInstant(g.since) ? Date.parse(g.since) : Number.NaN;
    const spentMs = running !== null ? running * 1000 : nowMs - startedMs;
    const progress = Number.isNaN(spentMs)
      ? 0
      : Math.min(Math.max(spentMs, 0) / ((typical ?? GATE_USUAL_MINUTES * 60) * 1000), 1);
    // A TRAIN's gate (128b5496) is the train being tested, not a car
    // being gated: it takes the train's id, the `train gate` tag and
    // its own kind, so the bay never reads as a PR car in the gates
    // (asked twice on 2026-09-14). The car branch below is unchanged.
    const tg = trainGateOf(g);
    if (!claimedBranches.has(g.branch)) {
      place({
        id,
        tag: tg?.tag ?? tagOf(g.branch),
        title: tg?.title ?? car?.title ?? g.branch,
        branch: g.branch,
        head: car?.head ?? null,
        kind: tg?.kind ?? car?.kind ?? 'gate-run',
        sim: car?.sim ?? false,
        station: 'gate',
        slot: i,
        trainId: tg?.trainId ?? null,
        tone: g.stale || troubled ? 'warn' : 'ok',
        lamp: g.stale || troubled ? 'warn' : 'working',
        status: g.stale
          ? `${tg ? 'testing the train' : 'gating'} · ${times ?? elapsed} · STALE — past the runner's usual; the verdict may never reach the packet, re-gate`
          : troubled
            ? `${tg ? 'testing the train' : 'gating'} · ${times ?? elapsed} · TROUBLED — running past 2× the median`
            : `${tg ? 'testing the train' : 'gating'} · ${times ?? elapsed}`,
        since: g.since,
      });
    }
    return {
      index: i,
      busy: true,
      branch: g.branch,
      packetId: g.packet_id,
      wagonId: id,
      tag: tg?.tag ?? tagOf(g.branch),
      since: g.since,
      elapsed,
      stale: g.stale,
      times,
      launchedAt: g.launched_at ?? null,
      troubled,
      progress,
    };
  });

  // THE GATE QUEUE — the lane feeding the bays. A run here has taken a
  // place in line (the server's `queued_at` order) and holds no bay: it
  // has no Job, no pod, no workspace. Drawn in the NEUTRAL tone, because
  // a queue is the pipeline working to its bound, not an alarm — the
  // distinction the floor learned from held greens.
  const queue = status?.gates.queued ?? [];
  // THE HEAD OF THE LINE (backlog 19227ca8, design 1e787fc2): a train
  // whose gate the bound refused holds the FIRST place and takes the next
  // bay that frees. It has no gate-run yet, so the server's queue does not
  // carry it — drawn here, ahead of every queued run, as the train-gate
  // wagon it becomes once filed. Neutral like the rest of the line: the
  // verdict row says when the wait has held long enough to be trouble.
  // Read by the place itself (`bound_wait`), not the wait reason, which
  // the conductor writes on every failed launch: a fault holds no place
  // in the line (backlog 82071657, review a2ace778). No train is placed
  // before this lane — locomotives are not wagons — so every one in the
  // list is drawn, and the lane's count below is the wagons placed here.
  const trainsFirst = yard.inFlight.filter(
    t => t.gate != null && t.gate.bound_wait !== null && t.gate.run === null && t.gate.fallback === null,
  );
  trainsFirst.forEach((t, i) => {
    place({
      id: t.id,
      tag: 'train gate',
      title: `train gate — ${t.title}, first in the gate line`,
      branch: '',
      head: null,
      kind: 'train-gate',
      sim: false,
      station: 'gate-queue',
      slot: i,
      trainId: t.id,
      tone: 'static',
      lamp: 'off',
      status: `waiting · first in line for the next bay · ${t.gate?.bound_wait ?? ''}`,
      since: t.gate?.wait_since ?? null,
    });
  });
  queue.forEach(q => {
    if (claimedBranches.has(q.branch)) return;
    const car = carByBranch.get(q.branch);
    const id = car && !claimedIds.has(car.id) ? car.id : q.packet_id;
    const tg = trainGateOf(q);
    place({
      id,
      tag: tg?.tag ?? tagOf(q.branch),
      title: tg?.title ?? car?.title ?? q.branch,
      branch: q.branch,
      head: car?.head ?? null,
      kind: tg?.kind ?? car?.kind ?? 'gate-run',
      sim: car?.sim ?? false,
      station: 'gate-queue',
      slot: trainsFirst.length + (q.position > 0 ? q.position - 1 : 0),
      trainId: tg?.trainId ?? null,
      tone: 'static',
      lamp: 'off',
      status: `queued · ${queueLabel(q)} · ${gateSupervisionLabel(status?.gate_queue_supervision, q.packet_id)} · next owner ${q.next_owner ?? 'unknown'}`,
      since: q.queued_at,
    });
  });

  // THE LOADING DOCK — parked cars in the station's own order, and the
  // HELD ones first, on the siding they cannot leave.
  //
  // A held car is drawn from the SERVER's `held_cars`, never from the
  // client dock: once the loading-dock station row learned that a held
  // car does not board (36c3d4ca), the queue lens stopped listing it, so
  // the client dock goes quiet about a car that is still standing there.
  // The dock loop skips anything in this lane by id, so a row the
  // station still admits is drawn once, as held.
  //
  // Neutral tone, lamp off: a brake deliberately on is not an alarm —
  // the distinction the floor learned from held greens. What IS the
  // alarm is a held car nothing draws at all.
  const heldCars = status?.held_cars ?? [];
  const heldCarIds = new Set(heldCars.map(h => h.id));
  const dockRows = new Map((status?.dock ?? []).map(d => [d.id, d]));
  let dockSlot = 0;
  yard.dock.forEach(c => {
    // A held car is drawn below from the server's lane, whether or not
    // the client dock still lists it — skipped here so it is ONE wagon,
    // held, never a parked one beside a held twin.
    if (claimedIds.has(c.id) || claimedBranches.has(c.branch) || heldCarIds.has(c.id)) return;
    // A struck car looks struck: one red behind it is the state in which
    // the NEXT red holds it out, so it takes the warn stripe the map
    // already paints and names the count (2bb0d014). Lamp stays ok — it
    // can still board; the stripe is the invitation to look first.
    const struck = (c.redTrains ?? 0) >= 1;
    const row = dockRows.get(c.id);
    place({
      id: c.id,
      ...base(c),
      title: row?.title || c.title,
      station: 'dock',
      slot: dockSlot,
      trainId: null,
      tone: struck ? 'warn' : 'ok',
      lamp: 'ok',
      status:
        (c.skipReason ? `parked · held: ${c.skipReason}` : 'parked · gated green, waiting to board') +
        redTrainsSuffix(c.redTrains),
      since: row?.parked_since ?? null,
    });
    dockSlot += 1;
  });
  // The held ones stand at the far end of the dock, after the cars that
  // can still leave it.
  heldCars.forEach(h => {
    if (claimedIds.has(h.id)) return;
    const fromDock = yard.dock.find(c => c.id === h.id);
    place({
      id: h.id,
      tag: tagOf(h.branch ?? ''),
      title: h.title || fromDock?.title || '',
      branch: h.branch ?? '',
      head: fromDock?.head ?? null,
      kind: fromDock?.kind ?? 'ship-a-change',
      sim: fromDock?.sim ?? false,
      station: 'dock',
      slot: dockSlot,
      trainId: null,
      tone: 'static',
      lamp: 'off',
      // The held reason stays first and the tone stays neutral; the
      // strike count is appended so the siding reads WHY as well as THAT
      // (2bb0d014). The count comes off the SERVER's row: the dock
      // station stops listing a held car (36c3d4ca), so the client's
      // CarRow is usually absent here, and reading it alone left a
      // twice-struck held car showing its reason sentence with the
      // strike invisible (ac80357b). The client row is the fallback for
      // an older server that states no count — never a fabricated one.
      status: `held — ${holdReason(h.reason)}${redTrainsSuffix(h.red_trains ?? fromDock?.redTrains)}`,
      since: h.parked_since,
    });
    dockSlot += 1;
  });

  // THE APPROACH, THE GATE EXIT AND THE GARAGE — the rows upstream of
  // the dock, each on the siding its verdict puts it on.
  const garageByBranch = new Map((status?.garage ?? []).map(g => [g.branch, g]));
  let approachSlot = 0;
  let limboSlot = 0;
  let garageSlot = 0;
  let publishing = 0;
  let held = 0;
  approachRows.forEach(row => {
    if (claimedBranches.has(row.branch)) return;
    const car = carByBranch.get(row.branch);
    const id = car && !claimedIds.has(car.id) ? car.id : row.id;
    const shared = {
      id,
      tag: tagOf(row.branch),
      title: car?.title ?? row.branch,
      branch: row.branch,
      head: car?.head ?? shortSha(row.sha),
      kind: car?.kind ?? (row.state === 'publishing' ? 'publish-request' : 'gate-run'),
      sim: car?.sim ?? false,
      trainId: null,
    };
    switch (row.state) {
      case 'publishing':
        publishing += 1;
        place({
          ...shared,
          station: 'approach',
          slot: approachSlot++,
          tone: 'static',
          lamp: 'working',
          status: row.note ? `publishing · requested by ${row.note}` : 'publishing',
          since: row.opened_on,
        });
        return;
      case 'gate-lost':
        // Never JUDGED — the runner died, or its receipt would not
        // parse. The gate exit, not the garage: nothing is known about
        // the branch, so it is neither rework nor fine.
        place({
          ...shared,
          station: 'limbo',
          slot: limboSlot++,
          tone: 'warn',
          lamp: 'warn',
          status: 'gate lost — the environment died before a verdict; re-gate',
          since: row.opened_on,
        });
        return;
      case 'gated-red': {
        const g = garageByBranch.get(row.branch);
        // WHICH check, then WHY (6730dccb): the receipt has carried the
        // assertion since #372, and a troubled packet must look
        // troubled without being opened. No excerpt, no claim.
        const why = g?.failed_line ?? null;
        place({
          ...shared,
          station: 'garage',
          slot: garageSlot++,
          tone: 'red',
          lamp: 'err',
          status: `garaged · red gate (${g?.failed_check ?? 'run died outside a check'})${why ? ` — ${why}` : ''} — rework`,
          why,
          since: g?.since ?? row.opened_on,
        });
        return;
      }
      case 'gated-green':
        place({
          ...shared,
          station: 'approach',
          slot: approachSlot++,
          tone: 'warn',
          lamp: 'warn',
          status: 'stranded green · gated, never parked — rebase + re-gate',
          since: row.opened_on,
        });
        return;
      case 'held':
        held += 1;
        place({
          ...shared,
          station: 'approach',
          slot: approachSlot++,
          tone: 'ok',
          lamp: 'off',
          status: `held — ${holdReason(row.hold)}`,
          since: row.opened_on,
        });
        return;
    }
  });
  // THE SIGNALS — lit by the lead locomotive, the one furthest along.
  // EXCEPT THE LAST. `proven` is not a stage any locomotive reaches (a
  // train's furthest is `arrived`) — proving is per car, in the shed
  // downstream of every train — so that lamp is lit by the shed: red
  // when a probe has failed, pulsing while a car is being inspected,
  // dark otherwise. A siding does not light it: nothing runs there.
  const lead = locos.reduce<Loco | null>((best, l) => (best === null || l.stage > best.stage ? l : best), null);
  const signals: Signal[] = STAGES.map((_, i) => {
    if (i === PROVEN_STAGE) {
      return shedTally.failed > 0 ? 'err' : shedTally.inspecting > 0 ? 'now' : 'off';
    }
    if (!lead) return 'off';
    if (i < lead.stage) return 'ok';
    if (i === lead.stage) return lead.blocked ? 'err' : 'now';
    return 'off';
  });

  // THE DEPARTURE BOARD — in flight along the line, then landed.
  const whereOf = (w: Wagon): string => {
    switch (w.station) {
      case 'approach':
        return 'Approach';
      case 'gate-queue':
        return `Gate queue · #${w.slot + 1}`;
      case 'gate':
        return `Gate bay ${w.slot + 1}`;
      case 'limbo':
        return 'Gate exit';
      case 'dock':
        return `Dock · slot ${w.slot + 1}`;
      case 'garage':
        return 'Garage';
      case 'train': {
        const l = w.trainId ? locoById.get(w.trainId) : undefined;
        return l ? `Track · ${locoName(l)} at ${STAGES[l.stage]}` : 'Track';
      }
      case 'arrivals':
        return `Arrivals · ${w.siding ?? 'software'}`;
      case 'cancelled':
        return 'Cancelled siding';
      case 'inspection-shed':
        return 'Inspection shed';
      case 'siding-event':
        return 'Siding · on an event';
      case 'siding-no-probe':
        return 'Siding · no probe';
    }
  };
  const sinceMs = (w: Wagon): number => {
    const ms = w.since ? Date.parse(w.since) : Number.NaN;
    return Number.isNaN(ms) ? Number.POSITIVE_INFINITY : ms;
  };
  // A withdrawn car is on neither half of the board: it is not in flight
  // and it did not land, and the board's two counts are exactly those.
  // The cancelled siding's own panel lists it.
  const inFlight = wagons
    .filter(w => w.station !== 'arrivals' && w.station !== 'cancelled')
    .sort(
      (a, b) =>
        STATION_RANK[a.station] - STATION_RANK[b.station] || a.slot - b.slot || sinceMs(a) - sinceMs(b),
    );
  // Newest first across all four sidings — the order they were placed.
  const landedRows = wagons.filter(w => w.station === 'arrivals');
  const boardRows: BoardRow[] = [
    ...inFlight.map(w => ({ id: w.id, where: whereOf(w), landed: false })),
    ...landedRows.map(w => ({ id: w.id, where: whereOf(w), landed: true })),
  ];

  // THE MACHINES — each label a fact the read model states.
  // The lane's count, not the drawn one: a stranded branch whose wagon
  // stands elsewhere (a car already claims it) is still stranded, and no
  // status at all is no reading — the label then says nothing about it.
  const stranded = status?.stranded.length ?? 0;
  const approachParts = [
    ...(stranded > 0 ? [`${stranded} stranded`] : []),
    ...(publishing > 0 ? [`${publishing} publishing`] : []),
    ...(held > 0 ? [`${held} held`] : []),
  ];
  const b = status?.boarding ?? null;
  // PARKED is what can board. A held car is on the dock and will not
  // move, and counting it in the number beside the boarding predicate
  // would say the dock is fuller than the conductor can act on — the
  // reading that said "2 parked, the threshold is met" while neither car
  // could board. Filtered by id so the count is the same whether or not
  // the client dock still lists them.
  const parked = yard.dock.filter(c => !heldCarIds.has(c.id)).length;
  const cooldown = b?.cooldown_remaining_minutes ?? null;
  // An empty dock is not held — there is nothing to hold — so it says
  // what the next car would meet; a dock with cars says what keeps
  // them, in the server's words, or that they depart on the next tick.
  const dockHeld = b?.held_because ?? null;
  const cooling = cooldown !== null && cooldown > 0;
  // NO READING comes first, because every sentence below is a claim
  // about what stands on the dock and an unserved station queue is
  // evidence for none of them. `empty` is the dangerous one: it reads
  // calm, and the case that produces it is a rollback past the row's
  // hold clause — somebody is already mid-incident. Same posture as the
  // conductor lamp's "no reading": state the absence, never a default.
  const unread = yard.dockStation.source !== 'station';
  // A board running now comes before the cooldown it started: for the
  // minute before its train appears, "empty · cooldown 30 min" read as a
  // board that left nothing behind (5b392fd4). The server's sentence.
  const boarding = b?.board_in_progress === true && dockHeld !== null;
  const dockLabel = unread
    ? 'no reading · the station queue did not serve'
    : boarding
      ? `${parked === 0 ? 'empty' : `${parked} parked`} · ${dockHeld}`
      : parked === 0
        ? cooling
          ? `empty · cooldown ${cooldown} min`
          : dockHeld === null && b?.next_board
            ? 'empty · boards on the next tick'
            : 'empty'
        : dockHeld !== null
          ? `${parked} parked · held: ${dockHeld}`
          : b?.next_board
            ? `${parked} parked · departs next tick`
            : cooling
              ? `${parked} parked · cooldown ${cooldown} min`
              : `${parked} parked`;
  // The held cars are appended rather than folded in: the rest of this
  // label is about when the dock BOARDS, and a held car is not waiting
  // for a tick — it is waiting for a person. An empty dock with a held
  // car on it reads "empty · 1 held", which is the true sentence.
  const heldCarLabel =
    heldCars.length > 0 ? `${dockLabel} · ${heldCars.length} held` : dockLabel;
  const garageCount = wagons.filter(w => w.station === 'garage').length;
  const withdrawnCount = wagons.filter(w => w.station === 'cancelled').length;

  return {
    now: status?.now ?? new Date(nowMs).toISOString(),
    wagons,
    locos,
    bays,
    signals,
    boardRows,
    machines: {
      approach: {
        label: approachParts.length > 0 ? approachParts.join(' · ') : 'clear',
        stranded,
        publishing,
        held,
      },
      dock: {
        label: heldCarLabel,
        parked,
        heldCars: heldCars.length,
        // A board at work is not a hold: this field is the production
        // panel's "dock held" stop, and handing it the in-progress
        // sentence listed a running board as a stopped machine (review
        // 4eb4ac93 on car 5f1cd0b8, item 5b392fd4). The label says it.
        held: boarding ? null : dockHeld,
        next: b?.next_board ?? null,
        cooldownMinutes: cooldown,
        lamp: !unread && parked > 0 ? 'ok' : 'off',
      },
      queue: { label: `${queueLaneLabel(queue, trainsFirst.length)} · ${gateSupervisionLabel(status?.gate_queue_supervision)}${queue.length ? ` · next owner ${[...new Set(queue.map(q => q.next_owner ?? 'unknown'))].sort().join(', ')}` : ''}`, count: queue.length + trainsFirst.length },
      garage: { label: garageCount > 0 ? `${garageCount} gated red` : 'empty', count: garageCount },
      arrivals: { label: `${landedRecently} landed · 24h`, landed: landedRecently },
      cancelled: { label: withdrawnCount > 0 ? `${withdrawnCount} withdrawn` : 'empty', count: withdrawnCount },
      inspection: { label: shedLabel(shedTally), ...shedTally, flakes, flakeLabel: flakeLabel(flakes) },
      conductor: conductorMachine(status?.conductor ?? null),
      runner: feeds.runner,
      cluster: feeds.cluster,
    },
  };
}
