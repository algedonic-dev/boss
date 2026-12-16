// The Receiving Yard's read model — the INBOUND third of the operator
// surface, upstream of the Marshalling Yard and the Crew Board.
//
// In a rail yard the receiving yard is where inbound trains stand
// before anything is sorted: this page is every packet that ASKS the
// platform for something — feedback, an alarm, a finding a session
// filed, a design question, a protocol step — from the moment it is
// opened until an actor takes it into a build, a review or a decision.
// David, 2026-09-12: "We haven't fixed up visualization upstream of the
// Crew Board that helps us see inbound jobs better." The prototype this
// ports ran on a live read and found eight of his own feedback packets
// standing, the oldest 21 days, and 67 of a week's 267 arrivals naming
// no channel at all.
//
// WHAT COUNTS AS INBOUND is derived from the workflow registry, not
// listed here by kind: a platform-category kind that is neither a chore
// (`maintenance-*`) nor the delivery pipeline. The pipeline set below
// is the one list this file keeps, and it is short because the
// pipeline's kinds are the ones the Train Yard already shows.
//
// A LANE IS WHAT THE SERVER READ, AND ONLY WHAT THE FILER RECORDED.
// Each row carries `lane: {lane, basis}` because this page asks the list
// for it (`lane=true`): the server reads the lane the filer recorded, in
// the one vocabulary (`boss_jobs::channels::lane_of`), and a packet whose
// filer named none is `unclassified` — never guessed into a lane, because
// the whole reason this page exists is to make "where does our work come
// from" a fact instead of a feeling. Until backlog 1eea4554 this file
// kept a six-lane vocabulary and three kind lists of its own and read a
// key no filer writes, so 0 of 1,626 arrivals read as recorded while 492
// of them had recorded one; `regions/receiving.rs` pins that no rule
// grows back here.
//
// NO NUMBER THIS SURFACE MAKES UP. A page that truncated (`total` past
// the rows read) is reported as such by the page; a failed read is a
// failure, never an empty track.

import { isHumanActor } from '../../data/actor';
import { fetchRemote, type Remote } from '../../data/remote';
import { escalates, type Priority } from '../../jobs/priority';
import { failedVerb, type FailedVerb } from '../../steps/failedVerb';

// ---------------------------------------------------------------------
// Which kinds are inbound
// ---------------------------------------------------------------------

/** The delivery pipeline: a packet of these kinds is a car in transit or
 *  the machinery moving it. The Train Yard and shop floor show them. */
export const PIPELINE_KINDS: ReadonlySet<string> = new Set([
  'pr-train',
  'gate-run',
  'ship-a-change',
  'ops-request',
  'park-a-job',
  'emergency-merge',
  'repair-a-train',
  'publish-request',
  'regenerate-deployment',
  'agent-run',
]);

export type WorkflowRow = Readonly<{ kind: string; category: string; status: string }>;

const str = (v: unknown): string | null => (typeof v === 'string' && v !== '' ? v : null);

export function parseWorkflows(raw: unknown): ReadonlyArray<WorkflowRow> {
  const list = Array.isArray(raw)
    ? raw
    : Array.isArray((raw as { data?: unknown } | null)?.data)
      ? ((raw as { data: unknown[] }).data)
      : [];
  return list.flatMap((w) => {
    const r = w as Record<string, unknown>;
    const kind = str(r.kind);
    return kind
      ? [{ kind, category: str(r.category) ?? '', status: str(r.status) ?? 'active' }]
      : [];
  });
}

/** Active platform kinds that are neither chores nor the pipeline, sorted. */
export function inboundKinds(workflows: ReadonlyArray<WorkflowRow>): ReadonlyArray<string> {
  return [
    ...new Set(
      workflows
        .filter((w) => w.status === 'active' && w.category === 'platform')
        .map((w) => w.kind)
        .filter((k) => !k.startsWith('maintenance-') && !PIPELINE_KINDS.has(k)),
    ),
  ].sort();
}

// ---------------------------------------------------------------------
// Lane — the server's reading, drawn as it came
// ---------------------------------------------------------------------

export type LaneBasis = 'recorded' | 'unclassified';

export type LaneReading = Readonly<{ lane: string; basis: LaneBasis }>;

/** What the server answers for a packet whose filer recorded no lane. */
export const UNCLASSIFIED: LaneReading = { lane: 'unclassified', basis: 'unclassified' };

/** The `lane` the server put on a listed row. The read asks for it, and a
 *  server that cannot answer `lane=true` refuses the whole read (400),
 *  so a row without one is not something this page's read returns; it
 *  is drawn unclassified rather than dropped, because a lost packet
 *  would shrink every count on the page. */
export function laneOf(row: unknown): LaneReading {
  const l = ((row ?? {}) as { lane?: unknown }).lane as Record<string, unknown> | undefined;
  const lane = str(l?.lane);
  return lane !== null && l?.basis === 'recorded' ? { lane, basis: 'recorded' } : UNCLASSIFIED;
}

/** The lanes to draw: every recorded lane the rows carry, in the
 *  server's spelling and alphabetical, then `unclassified` — always,
 *  because it is the reading this page exists to make, and an empty
 *  track there is an answer. */
export function lanesOf(rows: ReadonlyArray<InboundRow>): ReadonlyArray<string> {
  const recorded = [
    ...new Set(rows.filter((r) => r.laneBasis === 'recorded').map((r) => r.lane)),
  ].sort();
  return [...recorded, UNCLASSIFIED.lane];
}

/** A hue per lane, by the lane's place in [`lanesOf`], so one reading
 *  paints a lane alike in the chart, the tracks and the manifest. Ten,
 *  for the ten lanes a filer may name; `unclassified` is the faint one,
 *  because it is the absence of an answer. */
const LANE_COLORS: ReadonlyArray<string> = [
  'var(--signal)',
  'var(--err)',
  'var(--warn)',
  'var(--ok)',
  'var(--busy)',
  'var(--map-line-publish)',
  'var(--map-line-tenant)',
  'var(--fog)',
  'var(--map-line-delivery)',
  'var(--map-line-siding)',
];

export function laneColor(lane: string, lanes: ReadonlyArray<string>): string {
  const i = lanes.indexOf(lane);
  return lane === UNCLASSIFIED.lane || i < 0
    ? 'var(--text-faint)'
    : (LANE_COLORS[i % LANE_COLORS.length] ?? 'var(--text-faint)');
}

// ---------------------------------------------------------------------
// Origin — where an item came from, as the server read it
// ---------------------------------------------------------------------

// THE SOURCE AND AREA ARE THE SERVER'S (design 3036296f mechanism D,
// backlog 9b473d4a), the way the lane is: this page asks the list for
// `origin=true` and each row carries `origin: {source: {basis, kind,
// key, id, branch}, area}`, read by `boss_jobs::origin::origin_of` — the
// rule the receiving REGION tallies too. This file groups by the `key`
// it was handed and reads no metadata key of its own; the pin
// `the_receiving_yard_groups_by_the_origin_the_server_read`
// (regions/receiving.rs) holds that, and the words below, to the server.

/** Why a source reads as it does: `recorded` groups by source; every
 *  other basis is the one "no recorded source" group, named. */
export type SourceBasis = 'recorded' | 'ad-hoc' | 'prose' | 'unreadable' | 'missing';

export type SourceRead = Readonly<{
  /** The server's word — a basis this page does not know is kept as
   *  sent and drawn unrecorded, never promoted to a source. */
  basis: SourceBasis | string;
  kind: string | null;
  key: string | null;
  id: string | null;
  branch: string | null;
}>;

const NO_SOURCE: SourceRead = { basis: 'missing', kind: null, key: null, id: null, branch: null };

/** The source and area the server put on a listed row. A row without
 *  them is not something this page's read returns (a server that cannot
 *  answer `origin=true` refuses the read, 400); it is drawn with no
 *  recorded source rather than dropped. */
export function originOf(row: unknown): Readonly<{ source: SourceRead; area: string | null }> {
  const o = ((row ?? {}) as { origin?: unknown }).origin as Record<string, unknown> | undefined;
  const s = (o?.source ?? {}) as Record<string, unknown>;
  const basis = str(s.basis) ?? NO_SOURCE.basis;
  const key = str(s.key);
  const source: SourceRead =
    basis === 'recorded' && key !== null
      ? { basis, kind: str(s.kind), key, id: str(s.id), branch: str(s.branch) }
      : { ...NO_SOURCE, basis: basis === 'recorded' ? 'unreadable' : basis };
  return { source, area: str(o?.area) };
}

/** The one kind filed with a source (`boss job file --source`); the
 *  other inbound kinds are not, so they are not tallied by it. */
export const SOURCED_KIND = 'backlog-item';

/** How n sources of a kind read in a sentence — "71 items from 14 car
 *  reviews". `boss_jobs::origin::kind_noun`, pinned equal to it. */
const KIND_NOUNS: ReadonlyArray<readonly [string, string, string]> = [
  ['car', 'car', 'cars'],
  ['gate-run', 'gate run', 'gate runs'],
  ['agent-run', 'agent run', 'agent runs'],
  ['packet', 'packet', 'packets'],
  ['review', 'car review', 'car reviews'],
];

export function kindNoun(kind: string, n: number): string {
  const [, one, many] =
    KIND_NOUNS.find(([k]) => k === kind) ?? KIND_NOUNS.find(([k]) => k === 'packet')!;
  return n === 1 ? one : many;
}

export type KindTally = Readonly<{ kind: string; items: number; sources: number; urgent: number }>;

const items = (n: number): string => `${n} item${n === 1 ? '' : 's'}`;

/** "71 items from 14 car reviews, 9 urgent" — design 3036296f's own
 *  example, with urgent (the priority every item records) where it said
 *  blocking, since no item records a blocking flag. */
export function kindSentence(t: KindTally): string {
  const head = `${items(t.items)} from ${t.sources} ${kindNoun(t.kind, t.sources)}`;
  return t.urgent > 0 ? `${head}, ${t.urgent} urgent` : head;
}

export type SourceGroup = Readonly<{
  key: string;
  kind: string;
  /** What the group is named by: the branch, else the id's first 8. */
  label: string;
  /** The packet to link to, when the reading carries one. */
  id: string | null;
  rows: ReadonlyArray<WaitingRow>;
  urgent: number;
}>;

export type AreaGroup = Readonly<{ area: string; rows: ReadonlyArray<WaitingRow>; urgent: number }>;

export type Provenance = Readonly<{
  /** The standing backlog items read. */
  items: number;
  kinds: ReadonlyArray<KindTally>;
  groups: ReadonlyArray<SourceGroup>;
  unrecorded: Readonly<{ rows: ReadonlyArray<WaitingRow>; byBasis: Readonly<Record<string, number>> }>;
  areas: ReadonlyArray<AreaGroup>;
  noArea: ReadonlyArray<WaitingRow>;
}>;

// Urgent here is the band that escalates, Critical — emergency, urgent
// and a Critical number alike — as the Rust receiving region counts it
// (review 1157e2b7, B1). It counted the urgent word alone until backlog
// cff9ba35 (car 2b-2b-1 of design 67f17da0, 2026-12-07).
const urgentIn = (rows: ReadonlyArray<WaitingRow>): number =>
  rows.filter((r) => escalates(r.priority)).length;

const largestFirst = <T extends { rows: ReadonlyArray<unknown> }>(key: (t: T) => string) =>
  (a: T, b: T): number => b.rows.length - a.rows.length || key(a).localeCompare(key(b));

/** THE UNTRIAGED PILE, NOT FLAT: the standing backlog items grouped by
 *  the source key the server read and by area, with the unrecorded as
 *  one group counted by basis. Pure; the page draws what it returns. */
export function provenance(standing: ReadonlyArray<WaitingRow>): Provenance {
  const mine = standing.filter((r) => r.kind === SOURCED_KIND);
  const recorded = mine.filter((r) => r.source.basis === 'recorded' && r.source.key !== null);
  const groups = [...new Set(recorded.map((r) => r.source.key!))]
    .map((key): SourceGroup => {
      const rows = recorded.filter((r) => r.source.key === key);
      const first = rows[0]!.source;
      return {
        key,
        kind: first.kind ?? '',
        label: first.branch ?? (first.id !== null ? first.id.slice(0, 8) : key),
        id: rows.map((r) => r.source.id).find((id) => id !== null) ?? null,
        rows,
        urgent: urgentIn(rows),
      };
    })
    .sort(largestFirst((g) => g.key));
  const kinds = [...new Set(groups.map((g) => g.kind))]
    .map((kind): KindTally => {
      const of = groups.filter((g) => g.kind === kind);
      const rows = of.flatMap((g) => g.rows);
      return { kind, items: rows.length, sources: of.length, urgent: urgentIn(rows) };
    })
    .sort((a, b) => b.items - a.items || a.kind.localeCompare(b.kind));
  const unrecordedRows = mine.filter((r) => !recorded.includes(r));
  const byBasis = unrecordedRows.reduce<Record<string, number>>(
    (acc, r) => ({ ...acc, [r.source.basis]: (acc[r.source.basis] ?? 0) + 1 }),
    {},
  );
  const areas = [...new Set(mine.flatMap((r) => (r.area === null ? [] : [r.area])))]
    .map((area): AreaGroup => {
      const rows = mine.filter((r) => r.area === area);
      return { area, rows, urgent: urgentIn(rows) };
    })
    .sort(largestFirst((a) => a.area));
  return {
    items: mine.length,
    kinds,
    groups,
    unrecorded: { rows: unrecordedRows, byBasis },
    areas,
    noArea: mine.filter((r) => r.area === null),
  };
}

/** The kind a person files through the feedback door. The feedback
 *  reading counts it by KIND, not by lane: measured 2026-09-26, 17 of the
 *  19 user-feedback packets in the window recorded no lane, and reading a
 *  lane off the kind is the rule this file stopped keeping. */
export const FEEDBACK_KIND = 'user-feedback';

// ---------------------------------------------------------------------
// Rows — one parse at the fetch site
// ---------------------------------------------------------------------

/** A ready step, and — when the ops verb it waits on FAILED — the
 *  note the dispatcher left on it (backlog 074e1287): the step is
 *  still ready, the packet is troubled, and the manifest must say so. */
export type ReadyStep = Readonly<{ kind: string; who: string | null; failed: FailedVerb | null }>;

export type InboundRow = Readonly<{
  id: string;
  kind: string;
  title: string;
  status: 'open' | 'closed';
  openedOn: string;
  closedOn: string | null;
  /** As the read served it: today's stored word, or the number the
   *  next car serves (design 67f17da0 D1). */
  priority: Priority | string;
  /** The lane the server read ([`laneOf`]). */
  lane: string;
  laneBasis: LaneBasis;
  /** Where it came from and its area, as the server read them ([`originOf`]). */
  source: SourceRead;
  area: string | null;
  /** The steps an actor has CLAIMED and not finished, each with its
   *  claimant (`assignee_id`, which the claim CAS records): the holder
   *  reads them beside the ready ones (backlog 37f77b79). */
  active: ReadonlyArray<ReadyStep>;
  ready: ReadonlyArray<ReadyStep>;
  /** An actor has picked it up: a step other than its trigger has
   *  completed ([`takenIn`]). From then on it is marshalling's, not
   *  standing here (design 62de32ae decision 4). */
  takenIn: boolean;
}>;

/** THE INTAKE RULE — `regions.rs::taken_in`, the server's partition
 *  between receiving and marshalling, read the same way here so the
 *  receiving floor stands what the region's header counts. The intake
 *  step is the first step after the trigger, read off the step kinds:
 *  a `triage`, a `decide`, whatever a protocol put first. The trigger
 *  completes at admission, so it takes nothing in; a skipped step is
 *  not a completed one. Measured 2026-09-24: 216 of 232 open
 *  backlog-items were triaged and waiting on `build`, and this board
 *  stood every one of them. */
export const TRIGGER_STEP_KIND = 'trigger';

export function takenIn(steps: ReadonlyArray<Readonly<Record<string, unknown>>>): boolean {
  return steps.some((s) => s.status === 'completed' && s.kind !== TRIGGER_STEP_KIND);
}

export type JobsPage = Readonly<{ rows: ReadonlyArray<InboundRow>; total: number }>;

/** One open step as the board reads it — a ready one or a claimed one. */
function readStep(s: Readonly<Record<string, unknown>>): ReadyStep {
  return {
    kind: str(s.kind) ?? '',
    who: str(s.assignee_id),
    // The server's reading of the note (`failed_verbs=true`),
    // off a SLIM step — backlog ea80b5fd.
    failed: failedVerb(s.failed_verb),
  };
}

export function parseJobsPage(raw: unknown): JobsPage {
  const env = raw as { data?: unknown; total?: unknown } | null;
  const data = Array.isArray(env?.data) ? (env.data as ReadonlyArray<unknown>) : [];
  const total = typeof env?.total === 'number' ? env.total : 0;
  const rows = data.flatMap((j): InboundRow[] => {
    const r = j as Record<string, unknown>;
    const id = str(r.id);
    const kind = str(r.kind);
    const openedOn = str(r.opened_on);
    if (!id || !kind || !openedOn) return [];
    const steps = Array.isArray(r.steps) ? (r.steps as ReadonlyArray<Record<string, unknown>>) : [];
    const ln = laneOf(r);
    const origin = originOf(r);
    return [
      {
        id,
        kind,
        title: str(r.title) ?? '',
        status: r.status === 'closed' ? 'closed' : 'open',
        openedOn,
        closedOn: str(r.closed_on),
        priority: typeof r.priority === 'number' ? r.priority : str(r.priority) ?? 'standard',
        lane: ln.lane,
        laneBasis: ln.basis,
        source: origin.source,
        area: origin.area,
        active: steps.filter((s) => s.status === 'active').map(readStep),
        ready: steps
          .filter((s) => s.status === 'ready')
          .map((s) => ({
            ...readStep(s),
          })),
        takenIn: takenIn(steps),
      },
    ];
  });
  return { rows, total };
}

// ---------------------------------------------------------------------
// Holder, age, band
// ---------------------------------------------------------------------

export type Holder = Readonly<{ who: 'agent' | 'human' | 'nobody'; label: string }>;

/** Who the packet waits on, read off its ready AND its active steps:
 *  the claimant of an active step holds the packet (backlog 37f77b79,
 *  decided 2026-09-24) — reading ready steps alone drew a claimed
 *  packet on nobody and sent the reader to pick up work an actor was
 *  already doing. A person on any of them outranks the agent: the
 *  packet is standing for THEIR answer. */
export function holderOf(row: InboundRow): Holder {
  const open = [...row.active, ...row.ready];
  if (open.length === 0) return { who: 'nobody', label: 'no ready or active step' };
  const human = open.find((s) => s.who !== null && isHumanActor(s.who));
  if (human?.who) return { who: 'human', label: human.who };
  const agent = open.find((s) => s.who !== null);
  if (agent) return { who: 'agent', label: 'the agent' };
  return { who: 'nobody', label: 'unassigned' };
}

/** The manifest's step column: the claimed steps, each marked active,
 *  then the ready ones — so a packet drawn on its claimant also names
 *  the step it is held at (backlog 37f77b79). */
export function manifestSteps(row: InboundRow): string {
  const shown = [...row.active.map((s) => `${s.kind} (active)`), ...row.ready.map((s) => s.kind)];
  return shown.join(', ') || '—';
}

/** The first ready step whose verb FAILED, or null for a packet with
 *  none: what the manifest's troubled reading and the track's car
 *  title both read. Measured 2026-09-19: publish 254177e2's open-pr
 *  sat annotated for hours and this yard drew a healthy publish. */
export function failedStep(row: InboundRow): ReadyStep | null {
  return row.ready.find((s) => s.failed !== null) ?? null;
}

const DAY_MS = 86_400_000;
const utc = (day: string): number => Date.parse(`${day}T00:00:00Z`);

export function ageDays(openedOn: string, today: string): number {
  return Math.max(0, Math.round((utc(today) - utc(openedOn)) / DAY_MS));
}

/** The Marshalling Yard's proposed thresholds, shown here until the
 *  packet carries its own: triage within 3 days, anything within 14. */
export const AGE_THRESHOLDS = { aging: 3, stale: 14 } as const;

export type AgeBand = 'fresh' | 'aging' | 'stale';

export function ageBand(days: number): AgeBand {
  if (days > AGE_THRESHOLDS.stale) return 'stale';
  if (days > AGE_THRESHOLDS.aging) return 'aging';
  return 'fresh';
}

/** ISO days, oldest first, the last `n` ending on `today`. */
export function daysEndingOn(today: string, n: number): ReadonlyArray<string> {
  return Array.from({ length: n }, (_, i) =>
    new Date(utc(today) - (n - 1 - i) * DAY_MS).toISOString().slice(0, 10),
  );
}

// ---------------------------------------------------------------------
// The two views: arrivals per day, and what is standing
// ---------------------------------------------------------------------

export type DayFlow = Readonly<{
  day: string;
  arrived: number;
  byLane: Readonly<Record<string, number>>;
  /** Closed that day — including packets that arrived before the window. */
  left: number;
}>;

export function arrivalsByDay(
  rows: ReadonlyArray<InboundRow>,
  days: ReadonlyArray<string>,
): ReadonlyArray<DayFlow> {
  return days.map((day) => {
    const arrived = rows.filter((r) => r.openedOn === day);
    const byLane = arrived.reduce<Record<string, number>>(
      (acc, r) => ({ ...acc, [r.lane]: (acc[r.lane] ?? 0) + 1 }),
      {},
    );
    return {
      day,
      arrived: arrived.length,
      byLane,
      left: rows.filter((r) => r.closedOn === day).length,
    };
  });
}

export type WaitingRow = InboundRow &
  Readonly<{ age: number; band: AgeBand; holder: Holder }>;

/** A packet standing in receiving: open, and not yet taken in. */
export const standsHere = (r: InboundRow): boolean => r.status === 'open' && !r.takenIn;

/** Every packet standing in receiving, oldest first. */
export function waiting(rows: ReadonlyArray<InboundRow>, today: string): ReadonlyArray<WaitingRow> {
  return rows
    .filter(standsHere)
    .map((r) => {
      const age = ageDays(r.openedOn, today);
      return { ...r, age, band: ageBand(age), holder: holderOf(r) };
    })
    .sort((a, b) => b.age - a.age || a.kind.localeCompare(b.kind));
}

// ---------------------------------------------------------------------
// What the snapshot says
// ---------------------------------------------------------------------

export type Readings = Readonly<{
  feedbackStanding: Readonly<{ count: number; oldestDays: number }>;
  onOneActor: Readonly<{ count: number; of: number; actor: string }>;
  unrecorded: Readonly<{ count: number; of: number }>;
}>;

export function readings(
  rows: ReadonlyArray<InboundRow>,
  today: string,
  days: ReadonlyArray<string>,
): Readings {
  const standing = waiting(rows, today);
  const feedback = standing.filter((r) => r.kind === FEEDBACK_KIND);
  const holders = standing.map((r) => r.holder.label);
  const top = [...new Set(holders)]
    .map((label) => ({ label, n: holders.filter((h) => h === label).length }))
    .sort((a, b) => b.n - a.n)[0];
  const window = new Set(days);
  const arrived = rows.filter((r) => window.has(r.openedOn));
  return {
    feedbackStanding: {
      count: feedback.length,
      oldestDays: feedback.reduce((m, r) => Math.max(m, r.age), 0),
    },
    onOneActor: { count: top?.n ?? 0, of: standing.length, actor: top?.label ?? '—' },
    unrecorded: {
      count: arrived.filter((r) => r.laneBasis === 'unclassified').length,
      of: arrived.length,
    },
  };
}

// ---------------------------------------------------------------------
// Reads
// ---------------------------------------------------------------------

/** The registry: which kinds exist and what category each is. */
export function loadWorkflows(): Promise<
  Exclude<Remote<ReadonlyArray<WorkflowRow>>, { kind: 'loading' }>
> {
  return fetchRemote('/api/workflows', parseWorkflows);
}

/** One kind's packets: everything open, plus what closed inside the
 *  window. Real work only — the demo tenant's packets are not inbound.
 *  `lane=true` asks the server to put its lane reading on each row,
 *  `origin=true` its source-and-area reading, and `failed_verbs=true` a
 *  FAILED verb's note on each step that carries one — so the rows stay
 *  SLIM, with no step's metadata riding (backlog ea80b5fd). */
export function loadKind(
  kind: string,
  windowDays: number,
  limit: number,
  offset = 0,
): Promise<Exclude<Remote<JobsPage>, { kind: 'loading' }>> {
  return fetchRemote(
    `/api/jobs?kind=${encodeURIComponent(kind)}&simulated=false&closed_within=${windowDays}&lane=true&origin=true&failed_verbs=true&limit=${limit}&offset=${offset}`,
    parseJobsPage,
  );
}

/** EVERY packet of one kind in the window, page after page until the
 *  server's `total` — a limit is not a filter (design 62de32ae
 *  decision 4). This board read one page of 500 and, measured
 *  2026-09-24, backlog-item had 822 in the window: every count below
 *  it was a floor, said in a notice nobody reads as a number. A row a
 *  shifting page repeats is kept once. Any page failing fails the
 *  whole read — half a kind is not a kind. */
export async function loadEveryPage(
  kind: string,
  windowDays: number,
  pageSize: number,
  load: typeof loadKind = loadKind,
): Promise<Exclude<Remote<JobsPage>, { kind: 'loading' }>> {
  const read = async (
    offset: number,
    got: ReadonlyArray<InboundRow>,
  ): Promise<Exclude<Remote<JobsPage>, { kind: 'loading' }>> => {
    const page = await load(kind, windowDays, pageSize, offset);
    if (page.kind === 'failed') return page;
    const seen = new Set(got.map((r) => r.id));
    const rows = [...got, ...page.data.rows.filter((r) => !seen.has(r.id))];
    const next = offset + page.data.rows.length;
    return page.data.rows.length === 0 || next >= page.data.total
      ? { kind: 'ready', data: { rows, total: page.data.total } }
      : read(next, rows);
  };
  return read(0, []);
}

/** A kind whose read, taken to its total, kept fewer rows than that
 *  total: the listing moved under the read (backlog 3e96fe11). */
export type ShortRead = Readonly<{ kind: string; rows: number; total: number }>;

/** The kinds whose read came up short, each with the rows it kept and
 *  the total the server said. `pages[i]` is `kinds[i]`'s read. Since
 *  every kind is read to its total, a short read can only mean a page
 *  shifted during it — never a page limit. */
export function shortReads(
  kinds: ReadonlyArray<string>,
  pages: ReadonlyArray<JobsPage>,
): ReadonlyArray<ShortRead> {
  return kinds.flatMap((kind, i) => {
    const p = pages[i];
    return p && p.total > p.rows.length ? [{ kind, rows: p.rows.length, total: p.total }] : [];
  });
}

/** The notice's words for one short kind (decided 2026-09-24 on
 *  backlog 3e96fe11). It used to say "only 500 were read … the counts
 *  below are floors", false whenever it appeared: a notice whose words
 *  are wrong is worse than none. */
export function shortReadSentence(s: ShortRead): string {
  return `${s.rows} of ${s.total} read — the listing moved during the read`;
}
