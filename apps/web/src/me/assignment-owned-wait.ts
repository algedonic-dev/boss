// The assignments server routes a ready proof to the owner of its act,
// preserving the proof's assignee (owned_wait_queue::route, 09001f5a).
// The HTTP projection also carries the words on sibling steps of that
// car: metadata alone must not turn those into routed proof work.
// It also routes a held car's open review to the person its release is
// reserved for, with the release's facts under `release` (ee9a627a): the
// review stays its reviewer's, so the page offers no step action on it.
import { isWorldOwner, nonBlankProofString, proofString } from '../it/yard/proof-strings';

export type AssignmentOwnedWait = Readonly<{ owner: string; on: string; car: string }>;

type WaitRow = Readonly<{
  job_id: string;
  workflow: string;
  owned_wait?: unknown;
  step: Readonly<{ job_id: string; status: string; spec_slug?: string | null }>;
}>;

export function assignmentWait(row: WaitRow): AssignmentOwnedWait | null {
  const raw = row.owned_wait;
  if (raw === null || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const wait = raw as Record<string, unknown>;
  const owner = proofString(wait.owner);
  const on = proofString(wait.on);
  if (row.workflow !== 'ship-a-change' || wait.car !== row.job_id || row.step.job_id !== row.job_id
    || owner === null || on === null || nonBlankProofString(owner) === null
    || isWorldOwner(owner) || nonBlankProofString(on) === null) return null;
  // The server has no per-field text limit. Keep its full valid words;
  // PacketCard bounds the presentation with its existing branch style.
  return { owner, on, car: row.job_id };
}

export function routedOwnedWait(row: WaitRow): AssignmentOwnedWait | null {
  const proof = row.step.status === 'ready' && row.step.spec_slug === 'proven';
  return proof || isReservedRelease(row) ? assignmentWait(row) : null;
}

function isReservedRelease(row: WaitRow): boolean {
  const release = (row.owned_wait as Readonly<{ release?: unknown }> | null | undefined)?.release;
  return row.step.spec_slug === 'review' && typeof release === 'object' && release !== null;
}
