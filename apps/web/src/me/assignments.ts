// The My Day read surface: the assignments lens (queue-visibility Q1, in the decision record).
//
// The server owns the viewer, aliases and queue definition. Personal
// work is read independently of the role backlog, so a cut or failed
// shared read cannot bury the person's decisions (128e3917). Rows
// someone else holds are visible context, not claimable work.

import { carRow, partitionOf, type CarRow, type Partition } from '../it/yard/yard';
import { ageBand, ageDays, type AgeBand } from '../it/receiving/receiving';
import { isStandard, priorityRankOr, priorityText, type Priority } from '../jobs/priority';
import { readAssignments } from './assignment-read';
import { routedOwnedWait, type AssignmentOwnedWait } from './assignment-owned-wait';

export type AssignmentStep = Readonly<{
  id: string;
  job_id: string;
  kind: string;
  spec_slug?: string | null;
  title: string;
  status: string;
  assignee_id?: string | null;
  metadata?: Record<string, unknown> | null;
  /** The step kind's completion contract, from the StepType registry.
   *  Optional so a response from a server that predates it still
   *  parses — {@link needsAPerson} reads absent as human, the safe
   *  direction. */
  completion?: Completion | null;
  /** Is completing this step a decision (registry fact, same
   *  null-when-unknown contract as `completion`)? {@link isVerdict}
   *  falls back to the kind roster when absent. */
  decision_shaped?: boolean | null;
  /** Does the STEP'S OWN agent block hand it to an agent — a block,
   *  and no `human_only` requiring a person (boss-jobs
   *  `agent_spec::agent_takes`, backlog 1dd6d7ad)? The one fact on the
   *  row read off the step rather than its kind. Optional so a server
   *  that predates it still parses; absent reads as a person's. */
  agent_takes?: boolean | null;
}>;

export type AssignmentRow = Readonly<{
  job_id: string;
  job_title: string;
  due_on?: string | null;
  /** The day the packet was admitted (ISO date). The server has sent it
   *  since `boss orient`'s MY WORK needed an age (port.rs, 65a89769);
   *  this lens reads it for the founder's watch list (3bc896be).
   *  Optional so a server that predates it still parses — and then
   *  the row has NO age, never a zero one. */
  opened_on?: string | null;
  workflow: string;
  subject_kind: string;
  subject_id: string;
  /** Today's stored word, or the number the next car serves (design
   *  67f17da0 D1); `assignment-read.ts` admits either. */
  priority: Priority | string;
  /** The Job's admission-fixed partition (the word, 508cc38c) and its
   *  derived `simulated` bool, and its tags — the packet facts the card
   *  needs, carried on the row so this lens needs no second fetch.
   *  Optional so a response from a server that predates them still
   *  parses (they then read as a real packet, the same default the
   *  Job's own `serde(default)` takes). */
  partition?: Partition;
  simulated?: boolean;
  tags?: readonly string[];
  /** How many red trains have released this car — the conductor's
   *  `red_trains` stamp, read off the job's metadata by the server
   *  (boss-jobs port.rs AssignmentRow, d6e53a35). Optional so a row from
   *  a server that predates it still parses, and reads as a clean car. */
  red_trains?: number;
  owned_wait?: AssignmentOwnedWait;
  recovery_window?: RecoveryWindow | null;
  step: AssignmentStep;
}>;

export type RecoveryWindow =
  | Readonly<{ state: 'waiting'; until: string }>
  | Readonly<{ state: 'elapsed'; until: string }>
  | Readonly<{ state: 'unknown'; reason: string }>;

// The server's canonical reader judges the recorded deadline. This is
// explanatory context: neither queue membership nor action authority changes.
export function recoveryObservation(row: AssignmentRow): string | null {
  const window = row.recovery_window;
  if (window === undefined) return 'Recovery observation unavailable from this server';
  if (window === null) return null;
  if (window.state === 'waiting') return `Recovery observation until ${window.until}; work-taking may end it`;
  if (window.state === 'elapsed') return `Recovery observation elapsed at ${window.until}`;
  return `Recovery observation unknown: ${window.reason}; work-taking may end it`;
}

/// How a step reaches `completed` — the server sends the step kind's
/// `StepType::completion` on every row. `null` when this deployment's
/// registry does not know the kind.
export type Completion = string;

// Only known non-person contracts leave the human queue. A newer
// registry string stays unknown to this reader, never falsely automated.
const NON_PERSON_COMPLETIONS: ReadonlySet<Completion> = new Set([
  'agent', 'child-job', 'external', 'auto-on-materialize',
]);

function completionNeedsPerson(completion: Completion | null | undefined): boolean {
  return !NON_PERSON_COMPLETIONS.has(completion ?? '');
}

/// The upgrade the roster below documented arrived the same day it
/// shipped: `decision_shaped` is now a StepType registry fact the row
/// carries (the dispatcher became the second consumer — 291a73a7
/// option c routes decisions to people and executable work to the
/// agent off the same flag). The server's answer wins; the roster
/// survives only as the fallback for a server that predates the
/// field, and for kinds the registry does not know (correction-verdict
/// rides permissively with no StepType row).
export const VERDICT_KINDS: ReadonlySet<string> = new Set([
  'sign-off',
  'answer-question',
  'correction-verdict',
  'review-design',
]);

export function isVerdict(row: AssignmentRow): boolean {
  const decides =
    row.step.decision_shaped ?? VERDICT_KINDS.has(row.step.kind);
  return decides && completionNeedsPerson(row.step.completion);
}

export type MyDayQueues = Readonly<{
  /** Assigned to you AND verdict-shaped: sign-offs, reviews,
   *  corrections — the "what actually needs ME" list (d598681f). */
  verdicts: readonly AssignmentRow[];
  mine: readonly AssignmentRow[];
  /** Unassigned, role-matched, and a PERSON has to do it. */
  upForGrabs: readonly AssignmentRow[];
  /** Unassigned, role-matched, and the protocol says something other
   *  than a person completes it. See {@link needsAPerson}. */
  notMineToDo: readonly AssignmentRow[];
  inFlightElsewhere: readonly AssignmentRow[];
}>;

/// Does clearing this step require a human?
///
/// David, 2026-08-16: *"it probably makes sense to have a special
/// separation between jobs that are in a queue with a human-only
/// policy with jobs that agents are also eligible for as a practical
/// consideration"* — and the reason it is worth the column: *"We
/// intentionally do not want many protocols where policy requires a
/// human because that is slow."*
///
/// Read the completion contract, not a list of step kinds. The server
/// derives it from the registry; a new kind needs no client branch.
///
/// UNKNOWN COUNTS AS HUMAN. A missing contract puts the packet in
/// front of somebody rather than filing it under "an agent will get
/// to it", and being wrong in that direction costs a glance instead
/// of a stalled packet.
///
/// THE STEP CAN SAY MORE THAN ITS KIND (backlog 1dd6d7ad). A kind's
/// contract is one answer for every step of it, so a `checklist` —
/// human by kind — that carries its own agent block read to David as
/// his ("I thought you were ready for me because it was in my
/// backlog"). The server reads the step's declaration into
/// `agent_takes`; `true` files it with the automation, where a step
/// nothing picked up is still seen.
export function needsAPerson(row: AssignmentRow): boolean {
  if (row.step.agent_takes === true) return false;
  return completionNeedsPerson(row.step.completion);
}

// Actionable before blocked, then priority, then due date — the
// same ordering the old client-side filter used, applied per row. An
// unknown priority sorts as scheduled (the web's reader, jobs/priority).
export function orderQueue(rows: readonly AssignmentRow[]): AssignmentRow[] {
  return [...rows].sort((a, b) => {
    const aa = a.step.status === 'ready' || a.step.status === 'active' ? 0 : 1;
    const ab = b.step.status === 'ready' || b.step.status === 'active' ? 0 : 1;
    if (aa !== ab) return aa - ab;
    const pa = priorityRankOr(a.priority, 'scheduled');
    const pb = priorityRankOr(b.priority, 'scheduled');
    if (pa !== pb) return pa - pb;
    if (a.due_on && b.due_on) return a.due_on.localeCompare(b.due_on);
    if (a.due_on) return -1;
    if (b.due_on) return 1;
    return 0;
  });
}

/// The founder's watch list is "Yours to decide", oldest first.
///
/// Backlog 3bc896be, design 5877860d (decided 2026-09-21): David routed
/// a drive purchase to design review because `/it/design` was the one
/// surface that showed him what was waiting on HIM — and it sat there
/// two days looking handled. The design chose the per-actor queue that
/// already exists (these assigned verdicts, on My Day, which is `/`)
/// over a flag or a fourth page, and made age not optional (q2): a list
/// ordered by priority buries the packet that has waited longest under
/// whatever arrived urgent this hour, which is the garage's nine-hour
/// TROUBLED reading with a shorter list.
///
/// Actionable before blocked still — a pending step is not waiting on
/// anyone yet — then oldest `opened_on` first. A row without the date
/// (a server predating it) sorts after every dated row rather than
/// being given one. Priority breaks ties. Owned work (`mine`) keeps
/// {@link orderQueue}: it is pulled from, not watched.
export function orderVerdicts(rows: readonly AssignmentRow[]): AssignmentRow[] {
  // `sort` is stable, so a tie on both keys keeps orderQueue's priority
  // order underneath.
  return orderQueue(rows).sort((a, b) => {
    const aa = a.step.status === 'ready' || a.step.status === 'active' ? 0 : 1;
    const ab = b.step.status === 'ready' || b.step.status === 'active' ? 0 : 1;
    if (aa !== ab) return aa - ab;
    const oa = a.opened_on ?? '';
    const ob = b.opened_on ?? '';
    if (oa !== ob) {
      if (!oa) return 1;
      if (!ob) return -1;
      return oa.localeCompare(ob);
    }
    return 0;
  });
}

/// How long a row's packet has been open, and the band that decides how
/// the row reads. The days and the thresholds are the receiving yard's
/// (`ageDays`, `AGE_THRESHOLDS`: past 3 days aging, past 14 stale) —
/// one definition of "old", not a second copy (CLAUDE.md §9a).
///
/// It is the PACKET's age, from `opened_on`, the same measure MY WORK
/// and every station's `oldest_age_days` read: a step records no time
/// it became ready, so "waiting on you since" is not a fact the row can
/// carry yet. `null` when the row has no date — no age is shown, never
/// an invented one.
export type Waiting = Readonly<{ days: number; band: AgeBand }>;

export function waitingOf(row: AssignmentRow, today: string): Waiting | null {
  if (!row.opened_on) return null;
  const days = ageDays(row.opened_on, today);
  return { days, band: ageBand(days) };
}

export function splitQueues(
  rows: readonly AssignmentRow[],
  uid: string | readonly string[],
): MyDayQueues {
  const ids = new Set(typeof uid === 'string' ? [uid] : uid);
  const acts = new Set(rows.filter(row => {
    const wait = routedOwnedWait(row);
    return wait !== null && ids.has(wait.owner);
  }));
  const assigned = rows.filter(r => !acts.has(r) && ids.has(r.step.assignee_id ?? ''));
  const verdicts = assigned.filter(isVerdict);
  const mine = [...assigned.filter(r => !isVerdict(r)), ...acts];
  const unclaimed = rows.filter(r => !acts.has(r) && !r.step.assignee_id);
  const inFlightElsewhere = rows.filter(
    r => !acts.has(r) && r.step.assignee_id && !ids.has(r.step.assignee_id),
  );
  return {
    verdicts: orderVerdicts(verdicts),
    mine: orderQueue(mine),
    upForGrabs: orderQueue(unclaimed.filter(needsAPerson)),
    // An `agent`-completion step sitting unclaimed in a person's queue
    // is not work waiting for them — the dispatcher executes those on
    // `step.ready` and the human workforce never pulls them. So a row
    // here means the automation did not run, which is worth seeing and
    // is NOT worth burying in the same list as real work.
    notMineToDo: orderQueue(unclaimed.filter(r => !needsAPerson(r))),
    inFlightElsewhere: orderQueue(inFlightElsewhere),
  };
}

/// What the assignments call produced. A non-2xx (or the network
/// failing outright — `status: 0`) is an ERROR the page must say out
/// loud: collapsing it to an empty result is how "the server is down"
/// once rendered as "you have no work". Same honesty contract the
/// watchlist keeps with its unavailable/error states.
export type MyDayFetch =
  | { kind: 'ready'; queues: MyDayQueues; sharedError: string | null }
  | { kind: 'error'; status: number; reason?: string };

export async function fetchMyDay(
  uid: string,
  role: string,
  onPersonal?: (queues: MyDayQueues) => void,
): Promise<MyDayFetch> {
  const personal = await readAssignments(uid, role, true);
  if (personal.kind === 'error') return personal;
  const queues = splitQueues(personal.rows, personal.ids);
  // Publish personal decisions before the larger role read, which may
  // fail or never answer. A role backlog must not hold an approval hostage.
  onPersonal?.(queues);
  const shared = await readAssignments(uid, role, false);
  if (shared.kind === 'error') return { kind: 'ready', queues, sharedError: 'Shared work could not be read in full.' };
  if (JSON.stringify(personal.ids) !== JSON.stringify(shared.ids)) return { kind: 'ready', queues, sharedError: 'The signed-in identity changed while shared work was being read.' };
  const personalSteps = new Set(personal.rows.map(row => row.step.id));
  const others = shared.rows.filter(row => !personal.ids.includes(row.step.assignee_id ?? '') && !personalSteps.has(row.step.id));
  return { kind: 'ready', queues: splitQueues([...personal.rows, ...others], personal.ids), sharedError: null };
}

// My Day rows render as packet cards — the same card the train yard
// uses (feedback d69033dd: one card grammar across the network), built
// by the yard's one constructor (fb3b5ce1, 2026-09-14: this lens had
// its own literal and missed `redTrains` the day the yard read it).
// The row is a projection, not the Job — it names the packet and
// carries its sim flag, tags and strike count but no metadata and no
// steps — so the constructor gets exactly what the row holds and the
// packet-record facts it lacks (head, proof) read as absent, the way a
// car outside the yard's window does. The strike count is the first
// fact the server put on the row for this lens (d6e53a35, 2026-09-14:
// a builder's own struck car read clean here while the yard drew it
// struck, and the builder is who can act before the next red holds it);
// when the server puts more of the packet on the row, this call passes
// it and nothing else changes. Two fields are
// the lens's own and override: the actionable step rides the mono
// provenance line, and the chips are queue state (blocked / priority /
// due), not packet labels — the job's tags feed the sim predicate and
// stay off them.
export function assignmentPacket(row: AssignmentRow): CarRow {
  const actionable = row.step.status === 'ready' || row.step.status === 'active';
  const wait = routedOwnedWait(row);
  const observation = recoveryObservation(row);
  return {
    ...carRow({
      id: row.job_id,
      kind: row.workflow,
      title: row.job_title,
      tags: row.tags,
      partition: partitionOf(row),
      red_trains: row.red_trains,
    }),
    branch: `${wait ? `Waiting on your act: ${wait.on}` : row.step.title}${observation ? ` — ${observation}` : ''}`,
    tags: [
      ...(actionable ? [] : ['blocked']),
      ...(isStandard(row.priority) ? [] : [priorityText(row.priority) ?? String(row.priority)]),
      ...(row.due_on ? [`due ${row.due_on}`] : []),
    ],
  };
}

export type ClaimResult =
  | { kind: 'claimed' }
  | { kind: 'conflict'; holder: string | null; status: string }
  | { kind: 'error'; message: string };

// The claim hop: the CAS endpoint decides; a 409 names the holder so
// the queue can say "taken by X" instead of failing blankly.
export async function claimStep(
  jobId: string,
  stepId: string,
): Promise<ClaimResult> {
  const resp = await fetch(
    `/api/jobs/${encodeURIComponent(jobId)}/steps/${encodeURIComponent(stepId)}/claim`,
    { method: 'POST' },
  );
  if (resp.ok) return { kind: 'claimed' };
  if (resp.status === 409) {
    const body = (await resp.json().catch(() => ({}))) as {
      holder?: string | null;
      status?: string;
    };
    return {
      kind: 'conflict',
      holder: body.holder ?? null,
      status: body.status ?? 'unknown',
    };
  }
  return { kind: 'error', message: `HTTP ${resp.status}` };
}

// ---------------------------------------------------------------------
// Protocol filtering (David, 2026-08-14: "protocol-based My Queue
// filtering ... will make it much easier to see the specific jobs I
// want").
//
// Purely a lens over rows already fetched — `workflow` rides on every
// AssignmentRow, so this needs no second call and no server change.
// The counts come from the SAME rows the chips filter, so a chip can
// never advertise a number the list then contradicts.
// ---------------------------------------------------------------------

/** Every protocol present across the queues, with how many rows each
 *  holds, most-work-first then alphabetical. Counting every queue
 *  together is deliberate: the question a chip answers is "how much
 *  approval work is in front of me", not "how much of it is already
 *  mine". */
export function protocolCounts(
  queues: MyDayQueues | null,
): ReadonlyArray<{ workflow: string; count: number }> {
  if (!queues) return [];
  // Every queue the page can render, `verdicts` and `notMineToDo`
  // included — a chip that undercounts sends the reader to a protocol
  // filter that then shows rows the chip said were not there.
  const all = [
    ...queues.verdicts,
    ...queues.mine,
    ...queues.upForGrabs,
    ...queues.notMineToDo,
    ...queues.inFlightElsewhere,
  ];
  const tally = new Map<string, number>();
  for (const r of all) {
    if (!r.workflow) continue;
    tally.set(r.workflow, (tally.get(r.workflow) ?? 0) + 1);
  }
  return [...tally.entries()]
    .map(([workflow, count]) => ({ workflow, count }))
    .sort((a, b) => (b.count - a.count) || a.workflow.localeCompare(b.workflow));
}

/** `null` means no filter — every row. An unknown protocol yields an
 *  empty list rather than everything, so a stale chip selection reads
 *  as "nothing here" instead of silently widening the queue. */
export function filterByProtocol(
  rows: readonly AssignmentRow[],
  workflow: string | null,
): readonly AssignmentRow[] {
  if (workflow === null) return rows;
  return rows.filter((r) => r.workflow === workflow);
}
