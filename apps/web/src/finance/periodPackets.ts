import { fetchEvery } from '../data/paginated';
import type { Period } from './ledger';

type RecordValue = Record<string, unknown>;
const record = (v: unknown): RecordValue => {
  if (!v || typeof v !== 'object' || Array.isArray(v)) throw new Error('Expected a record');
  return v as RecordValue;
};
const text = (v: unknown): string => {
  if (typeof v !== 'string' || !v.trim()) throw new Error('Expected nonempty text');
  return v;
};

export type PeriodProtocol = Readonly<{
  kind: string;
  action: 'lock' | 'reopen';
  subject: Readonly<{ subject_kind: string; id: string }>;
  owner: string;
}>;
export type PeriodPacket = Readonly<{ id: string; title: string; period: string; stage: string; open: boolean; action: 'lock' | 'reopen' }>;
export type PeriodPackets = Readonly<{ protocols: readonly PeriodProtocol[]; packets: readonly PeriodPacket[] }>;

/** Protocol names, filing subject and ownership belong to the tenant. */
export function periodProtocols(raw: unknown): readonly PeriodProtocol[] {
  if (!Array.isArray(raw)) throw new Error('Period protocols: expected the workflow registry');
  return raw.flatMap((value): PeriodProtocol[] => {
    const row = record(value);
    const metadata = record(row.metadata ?? {});
    const action = metadata.ledger_period_action;
    if (action !== 'lock' && action !== 'reopen') return [];
    if (row.status !== 'active') return [];
    const subject = record(metadata.filing_subject);
    return [{ kind: text(row.kind), action, subject: { subject_kind: text(subject.subject_kind), id: text(subject.id) }, owner: text(metadata.filing_owner_id) }];
  });
}

export function periodPacket(raw: unknown, protocol: PeriodProtocol): PeriodPacket {
  const row = record(raw);
  if (row.kind !== protocol.kind || !Array.isArray(row.steps)) throw new Error('Period packet: wrong kind or missing steps');
  const metadata = record(row.metadata);
  const steps = row.steps.map(record);
  const periods = [metadata.period_id, ...steps.map(step => record(step.metadata).period_id)]
    .filter((v): v is string => typeof v === 'string' && v !== 'none');
  const ids = [...new Set(periods)];
  if (ids.length > 1) throw new Error(`Period packet ${text(row.id)} names conflicting periods`);
  const current = steps.find(step => step.status === 'active') ?? steps.find(step => step.status === 'ready');
  return { id: text(row.id), title: text(row.title), period: ids[0] ?? '', open: row.status === 'open',
    action: protocol.action, stage: current ? text(current.title) : row.status === 'closed' ? 'Closed' : 'Awaiting its next step' };
}

export async function loadPeriodPackets(): Promise<PeriodPackets> {
  const response = await fetch('/api/workflows');
  if (!response.ok) throw new Error(`Period protocols: HTTP ${response.status}`);
  const protocols = periodProtocols(await response.json());
  if (protocols.filter(row => row.action === 'lock').length !== 1
    || protocols.filter(row => row.action === 'reopen').length !== 1) {
    throw new Error('A unique close and reopening protocol must be published for this page');
  }
  const groups = await Promise.all(protocols.map(async protocol => {
    const result = await fetchEvery<unknown>(`/api/jobs?kind=${encodeURIComponent(protocol.kind)}&full=true`);
    if (result.kind !== 'ready') throw new Error(result.kind === 'failed' ? result.error : `Period packets: ${result.why}`);
    return result.data.map(row => periodPacket(row, protocol));
  }));
  return { protocols, packets: groups.flat() };
}

export function reopeningEnvelope(protocol: PeriodProtocol, period: Period, reason: string, today: string): RecordValue {
  if (protocol.action !== 'reopen' || period.kind !== 'month' || period.status !== 'locked'
    || !period.locked_at || !period.locked_checksum || !reason.trim()) {
    throw new Error('A locked month, its exact lock and a nonempty reason are required');
  }
  return { kind: protocol.kind, subject: protocol.subject, owner_id: protocol.owner,
    title: `Reopen ${period.starts_on}: ${reason.trim()}`, opened_on: today,
    status: 'open', priority: 'standard', tags: [],
    metadata: { period_id: period.id, locked_at: period.locked_at, locked_checksum: period.locked_checksum, reason: reason.trim() } };
}

export async function fileReopening(body: RecordValue): Promise<string> {
  const response = await fetch('/api/jobs', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) });
  if (!response.ok) throw new Error(`Reopening request: HTTP ${response.status}: ${await response.text()}`);
  return text(record(await response.json()).id);
}
