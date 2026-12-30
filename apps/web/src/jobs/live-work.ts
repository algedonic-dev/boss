// What an agent at work is saying, as the job page follows it (feedback
// a4e440f3, design 5763e2ca): the events of
// `GET /api/agent-runs/{run}/stream` folded into what the strip draws.
// The events and their meaning are the server's
// (`crates/core/boss-jobs/src/http/run_progress.rs`).

import { AGENT_RUN_EDGE } from '../steps/holder';
import type { Job } from './types';

/// The newest lines kept on the page. The server holds more.
export const SHOWN = 200;

export type Line = Readonly<{ seq: number; at: string; kind: 'tool' | 'text'; line: string }>;

/// `known` is the server's word for what it can vouch for: lines it holds,
/// a run that has said nothing, or a server that restarted since.
export type Work = Readonly<{
  state: 'opening' | 'live' | 'reconnecting' | 'unavailable' | 'ended' | 'gone' | 'closed';
  known: 'held' | 'none' | 'unknown';
  lines: readonly Line[];
  /// Lines were left out, by the server or by [`SHOWN`].
  cut: boolean;
}>;

export const OPENING: Work = { state: 'opening', known: 'none', lines: [], cut: false };

/// The run to watch from this packet's page: the packet itself while it is
/// a run at work, else the run on the step someone is working.
export function runOf(job: Job): string | null {
  if (job.status !== 'open') return null;
  const active = (job.steps ?? []).filter((step) => step.status === 'active');
  if (job.kind === 'agent-run') {
    return active.some((step) => step.spec_slug === 'building') ? job.id : null;
  }
  for (const step of active) {
    const run = step.metadata?.[AGENT_RUN_EDGE];
    if (typeof run === 'string' && run !== '') return run;
  }
  return null;
}

function line(data: unknown): Line | null {
  if (typeof data !== 'object' || data === null) return null;
  const { seq, at, kind, line } = data as Record<string, unknown>;
  return typeof seq === 'number' &&
    typeof at === 'string' &&
    (kind === 'tool' || kind === 'text') &&
    typeof line === 'string'
    ? { seq, at, kind, line }
    : null;
}

/// One event of the stream. A line already shown is passed over: a browser
/// that reconnects may be sent it again.
export function heard(work: Work, event: string, data: unknown): Work {
  switch (event) {
    case 'open': {
      const known = (data as { lines?: unknown } | null)?.lines;
      return {
        ...work,
        state: 'live',
        known: known === 'held' || known === 'unknown' ? known : 'none',
      };
    }
    case 'line': {
      const said = line(data);
      const last = work.lines.at(-1)?.seq ?? 0;
      if (said === null || said.seq <= last) return work;
      const lines = [...work.lines, said];
      return {
        ...work,
        state: 'live',
        lines: lines.slice(-SHOWN),
        cut: work.cut || lines.length > SHOWN,
      };
    }
    case 'missing':
      return { ...work, cut: true };
    case 'unavailable':
      return { ...work, state: 'unavailable' };
    case 'available':
      return { ...work, state: 'live' };
    case 'ended':
      return { ...work, state: 'ended' };
    case 'gone':
      return { ...work, state: 'gone' };
    default:
      return work;
  }
}

/// The connection broke. The browser opens it again by itself unless it is
/// `closed`, and until the server's own `open` nothing shown is live. The
/// lines stay, and the browser asks again from the last one.
export function interrupted(work: Work, closed: boolean): Work {
  return { ...work, state: closed ? 'closed' : 'reconnecting' };
}

/// What stands under the title.
export function standing(work: Work): string {
  const none = work.lines.length === 0;
  switch (work.state) {
    case 'opening':
      return 'Connecting…';
    case 'live':
      if (!none) return 'Live';
      return work.known === 'unknown'
        ? 'Live. BOSS restarted, and what was said before is not here yet.'
        : 'Live. The agent has said nothing yet.';
    case 'reconnecting':
      return none ? 'Reconnecting…' : 'Reconnecting… These are the last lines received.';
    case 'unavailable':
      return 'Not updating: this job could not be read. Trying again.';
    case 'ended':
      return none ? 'The agent has stopped work.' : 'The agent has stopped work. These were its last lines.';
    case 'gone':
      return 'You can no longer read this work.';
    case 'closed':
      return 'Not updating: the live connection was refused. Reload the page to try again.';
  }
}
