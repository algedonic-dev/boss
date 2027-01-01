// The Marshalling Yard's read model — the upstream third of the
// operator surface (packet babcb6cd; the design was settled on
// 2d4a5a8b and the prototype ran on real data).
//
// The Train Yard shows the last third of a car's life. This shows the
// first: what is waiting, on whom, for how long — and, the reason this
// exists rather than a depth board, WHETHER A BOTTLENECK IS FORMING.
//
// DEPTH IS NOT THE ANSWER, and the server says so in its own words.
// `GET /api/stations/load`: *"Depth is close to meaningless without a
// drain rate — ten role queues each read exactly 48 the day this was
// written and none was a bottleneck, they were a bug."* Forming is a
// rate question, so this module joins depth against
// `GET /api/stations/flow` — arrivals and departures over a window,
// counted from each step's own stamps (`step-window-v1`, design
// 7b8ed079): an arrival is a step that became ready at the station, a
// departure a step that completed there, which is what it served.
// Legacy step-events remain a separately labelled unit. It derives how long this
// queue would take to clear at the rate it is actually being worked.
//
// NO NUMBER THIS SURFACE MAKES UP. The yard's rule holds upstream. A
// station whose membership the log cannot be attributed to comes back
// `basis: "unavailable"` with the clause that blinded it, and it
// renders as that sentence — never as a zero, which on a queue board
// reads as "nothing is waiting". Such a station is also never named
// the constraint: naming it would be asserting a rate nobody counted.

import { readEnvelope } from '../../data/shape';
import { fetchRemote, type Remote } from '../../data/remote';
import { partitionOf, type Partition } from '@boss/web-kit/ui/packet-card';

// ---------------------------------------------------------------------
// Wire shapes — GET /api/stations/load and GET /api/stations/flow,
// parsed once here (house style: deserialize at the fetch call site).
// ---------------------------------------------------------------------

export type StationLoadRow = Readonly<{
  station: string;
  /** The STATION kind — equipment, constraint, actor — not a Workflow kind. */
  kind: string;
  /** The Workflow kind the station's predicate holds; `null` when the
   *  predicate spans kinds, or from a server that predates it. What a
   *  siding links to the per-kind Bottlenecks drill-down (c7c5c1de). */
  workflowKind: string | null;
  depth: number;
  /** Age of the oldest MEMBER PACKET, from its `opened_on` — packet
   *  age, not time-in-this-queue, which is what the server documents
   *  it to be. Over-reports rather than under-reports. */
  oldestAgeDays: number | null;
  /** Members that also stand at another station in the same read.
   *  `null` from a server that does not count it — unknown, not none. */
  alsoElsewhere: number | null;
  feed: StationFeed | null;
}>;

type FeedDetails = Readonly<{
  fedBy: readonly string[];
  readAt: string | null;
}>;

/** Whether one urgent build would pass a full feed (09bf454d Q3), as the
 *  server serves the pass. `unsaid` is a server that names no holder:
 *  unknown, never free. */
export type UrgentPass =
  | Readonly<{ kind: 'free' }>
  | Readonly<{ kind: 'held'; run: string }>
  | Readonly<{ kind: 'unsaid' }>;

export type StationFeed = FeedDetails & (
  | Readonly<{ kind: 'counted'; count: number; limit: number; room: number; mayStart: boolean; urgentPass: UrgentPass }>
  | Readonly<{ kind: 'unread'; limit: number | null; reason: string }>
);

/** The load read whole: its rows, and how many DISTINCT packets they
 *  hold between them — which is not their depths' sum, because a packet
 *  stands at every station whose predicate it matches (140a2222). */
export type StationLoadEnvelope = Readonly<{
  rows: ReadonlyArray<StationLoadRow>;
  /** `null` from a server that does not count it. */
  distinctPackets: number | null;
}>;

/** The two bases a counted flow row can carry: the step stamps (the
 *  server's default) and the legacy distinct-step cube. */
export type FlowBasis = 'step-window-v1' | 'step-events';

/** What the log could be made to say about one station's flow. */
export type StationFlowRow = Readonly<{
  station: string;
  basis: FlowBasis | 'unavailable';
  arrived: number | null;
  departed: number | null;
  served: number | null;
  net: number | null;
  unavailableReason: string | null;
}>;

export type StationFlowEnvelope = Readonly<{
  rows: ReadonlyArray<StationFlowRow>;
  /** Read off the envelope, never assumed: the server clamps it. */
  windowHours: number | null;
  asOf: string | null;
}>;

const num = (v: unknown): number | null => (typeof v === 'number' && Number.isFinite(v) ? v : null);
const str = (v: unknown): string | null => (typeof v === 'string' ? v : null);
const count = (v: unknown): number | null =>
  typeof v === 'number' && Number.isSafeInteger(v) && v >= 0 ? v : null;

// The three board reads. Each parse names its own read, because a body
// that is not the envelope is refused by the shared reader (backlog
// 67825067): until then `rows` coerced it to no rows, and no rows is
// what the board paints as "Every watched station is clear." The
// refusal is a throw, which fetchRemote hands the page as its failure
// line — the same line a 500 paints.
const LOAD_PATH = '/api/stations/load';
const FLOW_PATH = '/api/stations/flow';
const QUEUE_AGE_PATH = '/api/jobs/queue-age';

const strings = (v: unknown): string[] =>
  Array.isArray(v) ? v.filter((value): value is string => typeof value === 'string' && value !== '') : [];

function parseUrgentPass(raw: unknown): UrgentPass {
  if (typeof raw !== 'object' || raw === null || !('held_by' in raw)) return { kind: 'unsaid' };
  if (raw.held_by === null) return { kind: 'free' };
  return typeof raw.held_by === 'string' && raw.held_by !== '' ? { kind: 'held', run: raw.held_by } : { kind: 'unsaid' };
}

/** What a full feed does to the next build. A limit no station feeds has
 *  no claim to refuse (98a38ff6), so it is only shown. */
export function fullFeedLines(feed: StationFeed): readonly string[] {
  if (feed.kind !== 'counted' || feed.mayStart) return [];
  if (feed.fedBy.length === 0) return ['At its limit; nothing is refused'];
  const pass = feed.urgentPass;
  const urgent =
    feed.limit === 0 ? 'No urgent build may start either'
    : pass.kind === 'free' ? 'One urgent build may still start'
    : pass.kind === 'held' ? `No urgent build may start either: run ${pass.run.slice(0, 8)} has the one urgent place`
    : 'Whether an urgent build may start was not reported';
  return ['A new build or repair waits until there is room', urgent];
}

function parseFeed(raw: unknown): StationFeed | null {
  if (raw === null || raw === undefined) return null;
  const feed = typeof raw === 'object' && !Array.isArray(raw) ? raw as Record<string, unknown> : {};
  const readAt = str(feed.read_at);
  const details = {
    fedBy: strings(feed.fed_by),
    readAt: readAt !== null && Number.isFinite(Date.parse(readAt)) ? readAt : null,
  };
  const limit = count(feed.limit);
  const total = count(feed.count);
  const room = count(feed.room);
  const mayStart = feed.may_start;
  const unread = strings(feed.unread);
  if (unread.length === 0 && limit !== null && total !== null && room !== null && typeof mayStart === 'boolean') {
    return { ...details, kind: 'counted', limit, count: total, room, mayStart, urgentPass: parseUrgentPass(feed.urgent_pass) };
  }
  return { ...details, kind: 'unread', limit, reason: unread.join(' · ') || 'The station load returned an incomplete feed reading' };
}

export function parseStationLoad(raw: unknown): ReadonlyArray<StationLoadRow> {
  return readEnvelope(LOAD_PATH, raw).data
    .map((r) => ({
      station: str(r.station) ?? '',
      kind: str(r.kind) ?? '',
      workflowKind: str(r.workflow_kind),
      depth: num(r.depth) ?? 0,
      oldestAgeDays: num(r.oldest_age_days),
      alsoElsewhere: num(r.also_elsewhere),
      feed: parseFeed(r.feed),
    }))
    .filter((r) => r.station !== '');
}

export function parseStationLoadEnvelope(raw: unknown): StationLoadEnvelope {
  return {
    rows: parseStationLoad(raw),
    distinctPackets: num(readEnvelope(LOAD_PATH, raw).body.distinct_packets),
  };
}

/**
 * The sentence that stops the depth column being read as a count of
 * the work. Stations OVERLAP — every packet the agent station holds
 * also stands in its role's task queue — so the depths summed on
 * 2026-09-23 to 517 over 303 distinct packets, and a reader adding the
 * column overstated the work by 214 with nothing on the board to say
 * so (backlog 140a2222). Both figures are the server's own counts;
 * without the distinct one the sum is refused as a count rather than
 * offered as one. `null` when nothing stands anywhere.
 */
export function overlapLine(load: StationLoadEnvelope): string | null {
  const sum = load.rows.reduce((acc, r) => acc + r.depth, 0);
  if (sum === 0) return null;
  const distinct = load.distinctPackets;
  if (distinct === null) {
    return (
      `The depths sum to ${sum}, but the load read did not say how many distinct packets ` +
      `that is, and a packet can stand at more than one station, so the sum is not a count of the work.`
    );
  }
  if (distinct >= sum) {
    return `The depths sum to ${sum}, and no packet stands at two stations, so that is ${distinct} distinct packets.`;
  }
  const shared = [...load.rows]
    .filter((r) => (r.alsoElsewhere ?? 0) > 0)
    .sort((a, b) => b.depth - a.depth || a.station.localeCompare(b.station))
    .map((r) => `${r.station} ${r.alsoElsewhere} of ${r.depth}`)
    .join(', ');
  return (
    `The depths sum to ${sum} but hold ${distinct} distinct packets: a packet stands at every ` +
    `station whose predicate it matches, so ${sum - distinct} of those standings count a packet ` +
    `already counted at another station.` +
    (shared === '' ? '' : ` Also standing elsewhere: ${shared}.`)
  );
}

export function parseStationFlow(raw: unknown): StationFlowEnvelope {
  const { body, data } = readEnvelope(FLOW_PATH, raw);
  return {
    rows: data
      .map((r): StationFlowRow => {
        // The replay's `packet-membership-v1` retired with design
        // 7b8ed079 car 1; a row on any basis but these two is not a
        // count this board knows how to read, so it is not one.
        const basis: FlowBasis | null =
          r.basis === 'step-window-v1' ? 'step-window-v1' : r.basis === 'step-events' ? 'step-events' : null;
        const arrived = count(r.arrived);
        const served = count(r.served);
        // The legacy cube names no departures: what it served left.
        const departed = basis === 'step-window-v1' ? count(r.departed) : basis ? served : null;
        const complete = basis !== null && arrived !== null && served !== null && departed !== null;
        return {
          station: str(r.station) ?? '',
          basis: complete ? basis : 'unavailable',
          arrived,
          departed,
          served,
          net: complete ? arrived - departed : null,
          unavailableReason: str(r.unavailable_reason) ??
            (complete ? null : 'the flow basis or its counts are incomplete'),
        };
      })
      .filter((r) => r.station !== ''),
    windowHours: num(body.window_hours),
    asOf: str(body.as_of),
  };
}

// ---------------------------------------------------------------------
// The joined siding
// ---------------------------------------------------------------------

/** A queue's flow, or the honest reason there is none to show. */
export type SidingFlow =
  | { readonly kind: 'counted'; readonly basis?: FlowBasis; readonly departed?: number; readonly arrived: number; readonly served: number; readonly net: number }
  | { readonly kind: 'unavailable'; readonly reason: string };

export type Siding = Readonly<{
  station: string;
  kind: string;
  workflowKind: string | null;
  depth: number;
  oldestAgeDays: number | null;
  flow: SidingFlow;
}>;

/** The sentence a station gets when the flow read did not mention it
 *  at all — a station added between the two reads, or a flow read that
 *  failed. Still not a zero. */
const NOT_IN_FLOW_READ =
  'the flow read did not report this station, so its rate is unknown rather than nil';

/**
 * Depth (from `load`) joined to rate (from `flow`), keyed by station.
 * Sorted by pressure: the queues that are not draining first, then the
 * deepest, then the oldest. Empty queues sink to the bottom — they are
 * the answer to "where is the work NOT", which a board still wants to
 * be able to state, but never at the top.
 */
export function joinSidings(
  load: ReadonlyArray<StationLoadRow>,
  flow: StationFlowEnvelope,
): ReadonlyArray<Siding> {
  const byStation = new Map(flow.rows.map((r) => [r.station, r]));
  const joined: Siding[] = load.map((l) => {
    const f = byStation.get(l.station);
    const counted =
      f !== undefined && f.basis !== 'unavailable' && f.arrived !== null && f.served !== null && f.departed !== null;
    return {
      station: l.station,
      kind: l.kind,
      workflowKind: l.workflowKind,
      depth: l.depth,
      oldestAgeDays: l.oldestAgeDays,
      flow: counted
        ? {
            kind: 'counted',
            basis: f!.basis as FlowBasis,
            departed: f!.departed!,
            arrived: f!.arrived!,
            served: f!.served!,
            net: f!.net ?? f!.arrived! - f!.served!,
          }
        : { kind: 'unavailable', reason: f?.unavailableReason ?? NOT_IN_FLOW_READ },
    };
  });
  return [...joined].sort((a, b) => pressure(b) - pressure(a) || a.station.localeCompare(b.station));
}

/** Sort key only — never rendered. A stalled queue outranks a deep one
 *  outranks an old one, and an empty queue outranks nothing. */
function pressure(s: Siding): number {
  if (s.depth === 0) return -1;
  const stalled = s.flow.kind === 'counted' && s.flow.served === 0 ? 1_000_000 : 0;
  return stalled + s.depth * 10 + (s.oldestAgeDays ?? 0);
}

// ---------------------------------------------------------------------
// The rate reading
// ---------------------------------------------------------------------

/**
 * How long this queue would take to clear at the rate it was ACTUALLY
 * worked over the window: `depth / (served / windowHours)`.
 *
 * `null` means it is not draining — nothing left the queue in the
 * window, so there is no rate at which it clears. Deliberately null
 * rather than `Infinity` or some large number: a board that prints
 * "9999 h" invites the reader to compare it with a real figure, and a
 * queue nothing is leaving is a different KIND of fact from a slow one.
 */
export function drainHours(depth: number, served: number, windowHours: number): number | null {
  if (depth <= 0) return 0;
  if (served <= 0 || windowHours <= 0) return null;
  return (depth * windowHours) / served;
}

/**
 * The window a flow answer was COUNTED over — the envelope's own
 * `window_hours`, which the server clamps — and only when it does not
 * say, the hours the read asked for. Every figure judged per window
 * (clears-in, the constraint, why-not-moving) is judged in this, never
 * in the button pressed (backlog 371aa184: the envelope was parsed and
 * then ignored, so a 72 h count read as "served in the last 168h").
 */
export function answeredHours(flow: StationFlowEnvelope, asked: number): number {
  return flow.windowHours !== null && flow.windowHours > 0 ? flow.windowHours : asked;
}

/** What the board says beside the window buttons when the count it
 *  shows is not over the window pressed; nothing when it is. */
export function windowLine(answered: number, pressed: number): string | null {
  return answered === pressed ? null : `counted over ${answered}h, not the ${pressed}h pressed`;
}

export type Constraint =
  | { readonly kind: 'none'; readonly because: string }
  | {
      readonly kind: 'station';
      readonly station: string;
      readonly depth: number;
      readonly drainHours: number | null;
      readonly because: string;
      /** What the name was NOT judged against: the queues holding work
       *  whose rate is not counted, deepest first. `null` when every
       *  queue holding work was counted (backlog ba1fcc6d). */
      readonly unjudged: string | null;
    };

/**
 * Which queue is the constraint right now. One always is; naming it is
 * the point of the page.
 *
 * The rule: among queues that hold work AND whose rate was counted,
 * the constraint is the one that would take longest to clear at its
 * observed service rate — with "not draining at all" ranking above
 * every finite time, because a queue nothing leaves never clears.
 *
 * A queue whose rate could not be counted is NOT eligible. Naming it
 * would be asserting a rate nobody measured; instead, when the only
 * queues holding work are uncountable, this says so and names them.
 */
export function constraintOf(
  sidings: ReadonlyArray<Siding>,
  windowHours: number,
): Constraint {
  const holding = sidings.filter((s) => s.depth > 0);
  if (holding.length === 0) {
    return { kind: 'none', because: 'Nothing is waiting at any watched station.' };
  }
  const countable = holding.filter((s) => s.flow.kind === 'counted');
  if (countable.length === 0) {
    const names = holding.map((s) => s.station).join(', ');
    return {
      kind: 'none',
      because:
        `Work is held at ${names}, but no watched queue's rate could be counted ` +
        `from the log, so no queue can honestly be named the constraint.`,
    };
  }
  const ranked = [...countable].sort((a, b) => rank(b, windowHours) - rank(a, windowHours));
  const worst = ranked[0]!;
  const served = worst.flow.kind === 'counted' ? worst.flow.served : 0;
  const arrived = worst.flow.kind === 'counted' ? worst.flow.arrived : 0;
  const hours = drainHours(worst.depth, served, windowHours);
  const because =
    hours === null
      ? `${worst.depth} waiting, ${arrived} arrived and nothing left in the last ` +
        `${windowHours}h — this queue is not draining, so it clears at no rate at all.`
      : `${worst.depth} waiting against ${served} served in the last ${windowHours}h: ` +
        `${hours.toFixed(0)}h to clear at the rate it is actually being worked, ` +
        `longer than any other counted queue.`;
  return {
    kind: 'station',
    station: worst.station,
    depth: worst.depth,
    drainHours: hours,
    because,
    unjudged: unjudgedLine(countable, holding),
  };
}

/**
 * The sentence that keeps a named constraint from reading as the whole
 * answer. On 2026-09-23 the box named a 6-deep counted queue while 510
 * standings sat at two queues whose rate is not counted, and nothing in
 * the box said so (backlog ba1fcc6d, page-audit 7c228914 gap 1). The
 * blind queues stay ineligible — naming one would assert a rate nobody
 * counted — but what the name was judged WITHOUT is stated beside it.
 * "Standings", not packets: a packet stands at every station whose
 * predicate it matches (140a2222), so these depths overlap.
 */
function unjudgedLine(
  countable: ReadonlyArray<Siding>,
  holding: ReadonlyArray<Siding>,
): string | null {
  const blind = holding
    .filter((s) => s.flow.kind !== 'counted')
    .sort((a, b) => b.depth - a.depth || a.station.localeCompare(b.station));
  if (blind.length === 0) return null;
  const sum = (xs: ReadonlyArray<Siding>) => xs.reduce((acc, s) => acc + s.depth, 0);
  const counted = sum(countable);
  const unseen = sum(blind);
  return (
    `Named from the counted queues only, which hold ${counted} of ${counted + unseen} standings. ` +
    `${unseen} stand where no rate is counted — ${blind.map((s) => `${s.station} ${s.depth}`).join(', ')} — ` +
    `so this board cannot say whether the constraint is among them.`
  );
}

/** Sort key only. Not draining beats any finite clear time; ties break
 *  on depth so a stalled 41 outranks a stalled 2. */
function rank(s: Siding, windowHours: number): number {
  const served = s.flow.kind === 'counted' ? s.flow.served : 0;
  const hours = drainHours(s.depth, served, windowHours);
  return hours === null ? 1e12 + s.depth : hours;
}

/**
 * The Factorio grammar the floor uses, upstream: every queue states
 * why it is not moving, in a sentence, from measured facts only.
 */
export function whyNotMoving(s: Siding, windowHours: number): string {
  if (s.flow.kind === 'unavailable') {
    return s.depth === 0
      ? `Clear. Rate not counted — ${s.flow.reason}.`
      : `${s.depth} waiting; rate not counted — ${s.flow.reason}.`;
  }
  const { arrived, served, net } = s.flow;
  if (s.depth === 0) {
    return served > 0
      ? `Clear — ${served} served in the last ${windowHours}h.`
      : `Clear, and nothing arrived in the last ${windowHours}h.`;
  }
  if (served === 0) {
    // The oldest-item trend, stated from what was measured: with no
    // departure, the head of the queue is exactly the window older
    // than it was.
    return (
      `Nothing left this queue in the last ${windowHours}h (${arrived} arrived), ` +
      `so its oldest packet is ${windowHours}h older than it was.`
    );
  }
  const hours = drainHours(s.depth, served, windowHours);
  const clears = hours === null ? '' : ` — ${hours.toFixed(0)}h to clear at that rate`;
  if (net > 0) {
    return `${arrived} arrived, ${served} served: growing by ${net} a ${windowHours}h window${clears}.`;
  }
  if (net < 0) {
    return `${arrived} arrived, ${served} served: shrinking by ${-net} a ${windowHours}h window${clears}.`;
  }
  return `${arrived} arrived, ${served} served: holding level${clears}.`;
}

// ---------------------------------------------------------------------
// The waits — GET /api/jobs/queue-age
// ---------------------------------------------------------------------
//
// A station's `oldest_age_days` is the PACKET's age, from `opened_on`:
// a packet that spent eight days in review reads as eight days old the
// moment it arrives here. That is the honest per-station figure (a
// station predicate is packet-level) and it over-reports.
//
// The step-level answer — how long has THIS obligation waited, from
// the projection's `became_ready_at` stamp — is the queue-age lens, and
// it is what "on whom, since when" actually means. This page is its
// first reader.

export type Wait = Readonly<{
  jobId: string;
  jobKind: string;
  jobTitle: string;
  stepTitle: string;
  specSlug: string | null;
  status: string;
  assigneeId: string | null;
  waitingDays: number;
  /** False when the stamp is the `updated_at` fallback — a LOWER
   *  BOUND, and it has to render as one. */
  exact: boolean;
  /** The packet's partition (508cc38c), parsed at this boundary;
   *  `simulated` is derived from it — not-real. */
  partition: Partition;
  simulated: boolean;
}>;

export function parseQueueAge(raw: unknown): Readonly<{
  waits: ReadonlyArray<Wait>;
  now: string | null;
}> {
  const { body, data } = readEnvelope(QUEUE_AGE_PATH, raw);
  return {
    waits: data
      .map((r) => ({
        jobId: str(r.job_id) ?? '',
        jobKind: str(r.job_kind) ?? '',
        jobTitle: str(r.job_title) ?? '',
        stepTitle: str(r.step_title) ?? '',
        specSlug: str(r.spec_slug),
        status: str(r.status) ?? '',
        assigneeId: str(r.assignee_id),
        waitingDays: num(r.waiting_days) ?? 0,
        exact: r.exact === true,
        partition: partitionOf(r),
        simulated: partitionOf(r) !== 'real',
      }))
      .filter((w) => w.jobId !== ''),
    now: str(body.now),
  };
}

/**
 * The longest-waiting real obligations, longest first.
 *
 * Simulated packets are excluded, and not as a tidy-up: the brewery's
 * event time runs about a thousand times faster than the wall, so a
 * simulated wait measured against a real clock is a number with no
 * meaning that would sit permanently at the top of this table.
 */
export function longestWaits(waits: ReadonlyArray<Wait>, limit: number): ReadonlyArray<Wait> {
  return [...waits]
    .filter((w) => !w.simulated)
    .sort((a, b) => b.waitingDays - a.waitingDays)
    .slice(0, Math.max(0, limit));
}

/**
 * What the waits table leaves out, counted — the line under it.
 *
 * On 2026-09-23 the table showed 12 of 320 real obligations and said
 * neither number (backlog 18683a0a, page-audit 7c228914 gap 8), so a
 * display cap read as "these are the waits". The platform map already
 * draws "+N more" for what it cannot place; this is the same courtesy.
 * The total is always stated, cut or not, and the not-real waits
 * `longestWaits` drops (simulated or shadow — `simulated` is derived as
 * not-real at the parse) are counted too: dropping them is right, and
 * saying so is what keeps it from being a silent filter.
 */
export function waitsCountLine(waits: ReadonlyArray<Wait>, limit: number): string {
  const real = waits.filter((w) => !w.simulated).length;
  const simulated = waits.length - real;
  const shown = Math.min(real, Math.max(0, limit));
  const noun = real === 1 ? 'obligation' : 'obligations';
  return [
    `${shown} of ${real} outstanding ${noun}, longest first`,
    ...(shown < real ? [`+${real - shown} more not shown`] : []),
    ...(simulated > 0
      ? [`${simulated} on simulated or shadow packets not ranked`]
      : []),
  ].join(' · ');
}

/** Status counts cover the whole real queue, even when its table is capped
 *  (f9b75688). Unrecognised status is evidence, never presumed readiness. */
export function waitsStatusLine(waits: ReadonlyArray<Wait>): string {
  const real = waits.filter((w) => !w.simulated);
  const ready = real.filter((w) => w.status === 'ready').length;
  const working = real.filter((w) => w.status === 'active').length;
  const unknown = real.length - ready - working;
  return `${ready} READY · ${working} WORKING (ACTIVE)` +
    (unknown > 0 ? ` · ${unknown} status unknown` : '');
}

export function waitStatusText(w: Wait): string {
  if (w.status === 'ready') return 'READY';
  if (w.status === 'active') return 'WORKING (ACTIVE)';
  return w.status === '' ? 'Unknown' : `Unknown (${w.status})`;
}

/** How long it has waited — and, when the stamp is a fallback, that it
 *  is a floor rather than the figure. */
export function waitText(w: Wait): string {
  const magnitude =
    w.waitingDays >= 1 ? `${Math.floor(w.waitingDays)} d` : `${Math.round(w.waitingDays * 24)} h`;
  return w.exact ? magnitude : `at least ${magnitude}`;
}

// ---------------------------------------------------------------------
// Reads
// ---------------------------------------------------------------------

export function loadStations(): Promise<Exclude<Remote<StationLoadEnvelope>, { kind: 'loading' }>> {
  return fetchRemote(LOAD_PATH, parseStationLoadEnvelope);
}

export function loadFlow(
  windowHours: number,
): Promise<Exclude<Remote<StationFlowEnvelope>, { kind: 'loading' }>> {
  return fetchRemote(`${FLOW_PATH}?window_hours=${windowHours}`, parseStationFlow);
}

export function loadWaits(): Promise<
  Exclude<Remote<ReturnType<typeof parseQueueAge>>, { kind: 'loading' }>
> {
  return fetchRemote(QUEUE_AGE_PATH, parseQueueAge);
}
