// Assignments have a viewer and a snapshot as well as ordinary list paging.
// The generic whole-list reader owns the bound; this edge verifies those
// witnesses so an ignored selector or moving queue cannot become an empty day.
import { EVERY_PAGE, fetchEvery } from '../data/paginated';
import { priorityNumber } from '../jobs/priority';
import type { AssignmentRow } from './assignments';
import { assignmentWait, routedOwnedWait } from './assignment-owned-wait';

type Reading =
  | { kind: 'ready'; rows: readonly AssignmentRow[]; ids: readonly string[] }
  | { kind: 'error'; status: number; reason?: string };

function object(value: unknown): Record<string, unknown> {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) throw new Error('expected object');
  return value as Record<string, unknown>;
}
function integer(value: unknown): number {
  if (typeof value !== 'number' || !Number.isSafeInteger(value) || value < 0) throw new Error('invalid page count');
  return value;
}
function text(value: unknown): string {
  if (typeof value !== 'string' || value.length === 0) throw new Error('missing identity or text');
  return value;
}
function strings(value: unknown): string[] {
  if (!Array.isArray(value)) throw new Error('missing viewer');
  const result = value.map(text);
  if (new Set(result).size !== result.length) throw new Error('repeated viewer identity');
  return result;
}
function calendarDate(value: unknown): void {
  const raw = text(value);
  const parsed = new Date(`${raw}T00:00:00Z`);
  if (!Number.isFinite(parsed.getTime()) || parsed.toISOString().split('T')[0] !== raw) throw new Error('invalid calendar date');
}
function assignment(raw: unknown): AssignmentRow {
  const row = object(raw);
  for (const key of ['job_id', 'job_title', 'workflow', 'subject_kind', 'subject_id']) text(row[key]);
  // Today's stored word, any non-empty string as before, or the number
  // 0..1000 the next car serves (design 67f17da0 D1; car 2b-2b-1).
  if (typeof row.priority === 'number') {
    if (priorityNumber(row.priority) === null) throw new Error('invalid priority');
  } else text(row.priority);
  for (const key of ['due_on', 'opened_on']) {
    if (row[key] !== undefined && row[key] !== null) calendarDate(row[key]);
  }
  if (row.tags !== undefined && (!Array.isArray(row.tags) || !row.tags.every((tag: unknown) => typeof tag === 'string'))) throw new Error('invalid tags');
  if (row.simulated !== undefined && typeof row.simulated !== 'boolean') throw new Error('invalid simulation flag');
  if (row.red_trains !== undefined) integer(row.red_trains);
  if (row.recovery_window !== undefined && row.recovery_window !== null) {
    const window = object(row.recovery_window);
    if (window.state === 'unknown') text(window.reason);
    else if (window.state === 'waiting' || window.state === 'elapsed') {
      // Chrono emits signed extended years without JavaScript's six-digit
      // padding. Normalize that wire spelling, preserving the actual value.
      const until = text(window.until).replace(/^([+-])(\d{4,6})(?=-)/,
        (_whole: string, sign: string, year: string) => `${sign}${year.padStart(6, '0')}`);
      if (!Number.isFinite(Date.parse(until))) throw new Error('invalid recovery deadline');
    } else throw new Error('invalid recovery observation');
  }
  const step = object(row.step);
  for (const key of ['id', 'job_id', 'kind', 'title']) text(step[key]);
  if (step.job_id !== row.job_id || (step.status !== 'ready' && step.status !== 'active')) throw new Error('invalid workable step');
  if (step.assignee_id !== undefined && step.assignee_id !== null) text(step.assignee_id);
  if (step.spec_slug !== undefined && step.spec_slug !== null && typeof step.spec_slug !== 'string') throw new Error('invalid step slug');
  if (step.metadata !== undefined && step.metadata !== null) object(step.metadata);
  for (const key of ['agent_takes', 'decision_shaped']) {
    if (step[key] !== undefined && step[key] !== null && typeof step[key] !== 'boolean') throw new Error('invalid step declaration');
  }
  if (step.completion !== undefined && step.completion !== null && typeof step.completion !== 'string') throw new Error('invalid completion declaration');
  if (step.expected_executor !== undefined && step.expected_executor !== null && typeof step.expected_executor !== 'string') throw new Error('invalid executor declaration');
  return raw as AssignmentRow;
}

export async function readAssignments(uid: string, role: string, own: boolean): Promise<Reading> {
  let status = 0;
  let reason: string | undefined;
  let identity: string | null = null;
  let snapshot: string | null = null;
  let total: number | null = null;
  let ids: readonly string[] = [];
  const seen = new Set<string>();
  const result = await fetchEvery<AssignmentRow>(`/api/jobs/assignments?for=me${own ? '&held=own' : ''}`, {
    read: async url => {
      const response = await fetch(url);
      if (!response.ok) {
        status = response.status;
        throw new Error(`HTTP ${status}`);
      }
      try {
        const body = object(await response.json());
        const viewer = object(body.for);
        const currentIds = strings(viewer.ids);
        const roles = strings(viewer.roles);
        if (currentIds[0] !== uid || (own
          ? viewer.held !== 'own' || roles.length !== 0
          : (viewer.held !== undefined && viewer.held !== null) || !roles.includes(role))) throw new Error('different viewer selection');
        // Only canonical selection fields define identity. Harmless new
        // viewer metadata must not invalidate a whole queue read.
        const currentIdentity = JSON.stringify({ ids: currentIds, roles, held: own ? 'own' : null });
        const offset = integer(body.offset);
        const limit = integer(body.limit);
        const count = integer(body.total);
        const query = new URL(url, 'http://assignment-reader').searchParams;
        if (offset !== Number(query.get('offset')) || limit !== EVERY_PAGE || !Array.isArray(body.data)) throw new Error('invalid page witness');
        const rows = body.data.map(assignment);
        if (rows.length > limit || offset + rows.length > count) throw new Error('page exceeds total');
        const more = offset + rows.length < count;
        // The server marks every later page truncated, even its final one.
        if (body.has_more !== more || body.truncated !== (more || offset > 0)) throw new Error('invalid page continuation');
        if (typeof body.snapshot !== 'string' || !/^[a-f0-9]{64}$/.test(body.snapshot)) throw new Error('missing snapshot');
        if ((snapshot !== null && snapshot !== body.snapshot) || (identity !== null && identity !== currentIdentity) || (total !== null && total !== count)) throw new Error('queue changed while reading');
        for (const row of rows) {
          const wait = assignmentWait(row);
          if (row.owned_wait !== undefined && (!wait || !currentIds.includes(wait.owner))) throw new Error('inconsistent owned wait');
          const routed = routedOwnedWait(row);
          if (seen.has(row.step.id) || (own && !currentIds.includes(row.step.assignee_id ?? '')
            && !(routed && currentIds.includes(routed.owner)))) throw new Error('inconsistent assignment identity');
          seen.add(row.step.id);
        }
        snapshot = body.snapshot;
        identity = currentIdentity;
        total = count;
        ids = currentIds;
        return { ...body, data: rows };
      } catch (error) {
        reason = 'The queue response could not be verified. Refresh to try again.';
        throw error;
      }
    },
  });
  if (result.kind !== 'ready') {
    if (result.kind === 'truncated') reason = 'The queue could not be read in full. Refresh to try again.';
    return { kind: 'error', status, ...(reason ? { reason } : {}) };
  }
  // The generic reader can deduplicate incidental top-level ids. The
  // assignments total must still conserve every distinct step we read.
  if (result.data.length !== result.total) return { kind: 'error', status, reason: 'The queue response could not be verified. Refresh to try again.' };
  return { kind: 'ready', rows: result.data, ids };
}
