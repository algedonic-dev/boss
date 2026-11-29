import { expect, test } from 'bun:test';
import { periodPacket, periodProtocols, reopeningEnvelope } from './periodPackets';
import type { Period } from './ledger';

const protocols = periodProtocols([{ kind: 'fixture-reopen', status: 'active', metadata: {
  ledger_period_action: 'reopen', filing_subject: { subject_kind: 'custom', id: 'fixture-company' }, filing_owner_id: 'emp-founder',
} }]);
const protocol = protocols[0]!;
const month: Period = { id: 'period', kind: 'month', starts_on: '2026-09-01', ends_on: '2026-09-30', status: 'locked',
  locked_at: '2026-10-01T00:00:00Z', locked_by: 'emp-founder', locked_checksum: 'sha256:lock', locked_rule_version: 1,
  entry_count: 1, total_debits: 100, total_credits: 100 };

test('filing carries the exact lock and a reason into the tenant-declared protocol', () => {
  const body = reopeningEnvelope(protocol, month, '  Fix reconciliation  ', '2026-11-14');
  expect(body.kind).toBe('fixture-reopen');
  expect(body.subject).toEqual({ subject_kind: 'custom', id: 'fixture-company' });
  expect(body.metadata).toEqual({ period_id: month.id, locked_at: month.locked_at, locked_checksum: month.locked_checksum, reason: 'Fix reconciliation' });
});

test('a blank reason, open month, year or missing lock cannot file a reopening', () => {
  expect(() => reopeningEnvelope(protocol, month, '  ', '2026-11-14')).toThrow();
  for (const period of [{ ...month, status: 'open' as const }, { ...month, kind: 'year' }, { ...month, locked_at: null }, { ...month, locked_checksum: null }]) {
    expect(() => reopeningEnvelope(protocol, period, 'Correction', '2026-11-14')).toThrow();
  }
});

test('the page reads the packet step, and refuses conflicting or missing evidence', () => {
  const packet = { id: 'job', kind: 'fixture-reopen', title: 'Reopen September', status: 'open', metadata: { period_id: month.id },
    steps: [{ title: 'Founder review', status: 'ready', metadata: {} }] };
  expect(periodPacket(packet, protocol)).toMatchObject({ period: month.id, stage: 'Founder review', open: true });
  expect(() => periodPacket({ ...packet, steps: [{ title: 'Review', status: 'ready', metadata: { period_id: 'another' } }] }, protocol)).toThrow('conflicting');
  expect(() => periodPacket({ ...packet, steps: [{ title: 'Review', status: 'ready' }] }, protocol)).toThrow();
});

test('protocol discovery requires the registry and explicit filing identity', () => {
  expect(() => periodProtocols({ data: [] })).toThrow();
  expect(() => periodProtocols([{ kind: 'bad', status: 'active', metadata: { ledger_period_action: 'reopen' } }])).toThrow();
  expect(periodProtocols([{ kind: 'other', metadata: {} }])).toEqual([]);
});
