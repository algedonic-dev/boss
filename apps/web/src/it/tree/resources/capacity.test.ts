import { expect, test } from 'bun:test';
import { parseCapacity, acceptCapacity, capacityClaims } from './capacity';
import { parseTree } from '../station-tree';

const at = '2026-11-23T01:00:00Z';
const pool = (name: string, capacity: string | null = '4') => ({
  pool_key: name,
  pool: { name, version: 1, status: 'active', unit: 'slot', kind: 'flow', shape: 'capacity', capacity: capacity === null ? { state: 'unknown' } : { state: 'configured', amount: capacity } },
  held: '1', unreserved: capacity === null ? null : '3', unavailable: capacity === null ? 'capacity-unknown' : null,
  line: capacity === null ? [] : [{ station: 'build', holds: '0', drawn: '1' }, { station: 'company', holds: '4', drawn: '1', reserved: { build: '0' } }],
  line_room: capacity === null ? null : '3',
});
export const capacityWire = () => ({
  basis: 'current-reservation-ledger', consistency: 'read-only-repeatable-read; claim-ledger-and-registries-in-one-database',
  complete: true, station: 'build', read_finished_at: at, physical_use: null,
  station_rows: [{ id: 'root', name: 'company', status: 'active', version: 1 }, { id: 'build-id', name: 'build', status: 'active', parent: 'root', version: 1 }],
  pools: [pool('robots:test')], total_pools: 1,
  claims: [{ run: 'run-one', run_basis: 'claim-packet', claim: { id: 'claim-one', job_id: 'run-one', step_id: 'step-one', holder: 'executor-one', workflow_kind: 'agent-run', version: 3, claimed_at: at, allocations: [{ pool: 'robots:test', amount: '1', reserved: '0', borrowed: '1' }], observed: [{ pool: 'robots:test', levels: [{ station: 'build' }] }] } }],
  total_claims: 1, stock_obligations: [], total_stock_obligations: 0,
});

test('one complete reading keeps exact ledger quantities, holders, station room and timestamp', () => {
  const reading = parseCapacity(capacityWire(), 'build');
  expect(reading.at).toBe(at);
  expect(reading.pools[0]).toMatchObject({ name: 'robots:test', capacity: '4', held: '1', unreserved: '3', room: '3' });
  expect(reading.claims[0]).toMatchObject({ key: 'claim-one', holder: 'executor-one', jobId: 'run-one', station: 'build' });
  expect(reading.claims[0]?.draws).toEqual([{ pool: 'robots:test', amount: 1, station: 'build' }]);
  expect(reading.pools[0]?.levels).toEqual([
    { station: 'build', holds: '0', drawn: '1' },
    { station: 'company', holds: '4', drawn: '1' },
  ]);
});

test('unknown capacity is explicit while known-empty claims are legitimately empty', () => {
  const raw = { ...capacityWire(), pools: [{ ...pool('robots:test', null), held: '0' }], claims: [], total_claims: 0 };
  const reading = parseCapacity(raw, 'build');
  expect(reading.pools[0]).toMatchObject({ capacity: null, unreserved: null, room: null, why: 'capacity-unknown' });
  expect(reading.claims).toEqual([]);
});

test('decimal wire quantities are preserved without Number rounding', () => {
  const row = { ...pool('robots:test'), held: '0.100000000000000001', unreserved: '3.899999999999999999', line_room: '2.50' };
  expect(parseCapacity({ ...capacityWire(), pools: [row] }, 'build').pools[0]?.held).toBe('0.100000000000000001');
});

test('partial, wrong-basis, wrong-station, contradictory counts and duplicates refuse', () => {
  for (const bad of [
    { ...capacityWire(), complete: false },
    { ...capacityWire(), basis: 'open-run-count' },
    { ...capacityWire(), station: 'other' },
    { ...capacityWire(), total_claims: 2 },
    { ...capacityWire(), pools: [pool('robots:test'), pool('robots:test')], total_pools: 2 },
    { ...capacityWire(), claims: [...capacityWire().claims, ...capacityWire().claims], total_claims: 2 },
    { ...capacityWire(), read_finished_at: 'unread' },
    { ...capacityWire(), station_rows: [] },
    { ...capacityWire(), pools: [{ ...pool('robots:test'), held: '-1' }] },
    { ...capacityWire(), pools: [{ ...pool('robots:test'), pool: { ...pool('robots:test').pool, name: 'other' } }] },
  ]) expect(() => parseCapacity(bad, 'build')).toThrow();
});

test('a stale or other-station response cannot replace the current read', () => {
  const current = parseCapacity(capacityWire(), 'build');
  const old = { ...current, at: '2026-11-23T00:59:00Z' };
  expect(() => acceptCapacity(current, old)).toThrow();
  expect(() => acceptCapacity(current, { ...current, station: 'other' })).toThrow();
  expect(acceptCapacity(current, { ...current, at: '2026-11-23T01:00:01Z' }).at).toBe('2026-11-23T01:00:01Z');
});

test('inconsistent amounts, station lines, holder declarations and mixed layouts refuse', () => {
  const raw = capacityWire();
  for (const bad of [
    { ...raw, pools: [{ ...raw.pools[0], unreserved: '9' }] },
    { ...raw, pools: [{ ...raw.pools[0], line_room: null, unavailable: null }] },
    { ...raw, pools: [{ ...raw.pools[0], line: [{ station: 'other', holds: '4', drawn: '1' }] }] },
    { ...raw, pools: [{ ...raw.pools[0], line: [{ station: 'build', holds: '0', drawn: '1' }] }] },
    { ...raw, claims: [{ ...raw.claims[0], claim: { ...raw.claims[0]!.claim, observed: [...raw.claims[0]!.claim.observed, ...raw.claims[0]!.claim.observed] } }] },
    { ...raw, claims: [{ ...raw.claims[0], claim: { ...raw.claims[0]!.claim, allocations: [{ pool: 'missing', amount: '1' }] } }] },
    { ...raw, station_rows: [...raw.station_rows, { id: 'second-root', name: 'second-root', status: 'active', version: 1 }] },
  ]) expect(() => parseCapacity(bad, 'build')).toThrow();
});

test('an unknown holder station cannot silently become an empty placement', () => {
  const raw = capacityWire();
  const reading = parseCapacity(raw, 'build');
  const tree = parseTree({ data: raw.station_rows.map((station, i) => ({
    station, address: `station-${i}`, depth: i, children: i === 0 ? ['build'] : [],
  })) });
  expect(capacityClaims(reading, tree)).toHaveLength(1);
  const unplaced = { ...reading, claims: reading.claims.map((c) => ({ ...c, station: 'unknown-station', draws: c.draws.map((d) => ({ ...d, station: 'unknown-station' })) })) };
  expect(() => capacityClaims(unplaced, tree)).toThrow();
});

test('root capacity agrees while station admission room remains its own authoritative fact', () => {
  const raw = capacityWire();
  const p = raw.pools[0]!;
  const wrong = { ...p, line: [p.line[0], { ...p.line[1], holds: '5' }] };
  expect(() => parseCapacity({ ...raw, pools: [wrong] }, 'build')).toThrow();
  expect(parseCapacity(raw, 'build').pools[0]?.room).toBe('3');
  // D's root draw counts borrowing, not the global held total. A claim
  // using its own reserved share can leave the root's draw at zero.
  const reserved = { ...p, line: [{ station: 'build', holds: '4', drawn: '1' },
    { station: 'company', holds: '4', drawn: '0', reserved: { build: '4' } }] };
  expect(parseCapacity({ ...raw, pools: [reserved], station_rows: raw.station_rows.map((s) => s.name === 'build'
    ? { ...s, allocation: { 'robots:test': '4' } } : s) }, 'build').pools[0]?.held).toBe('1');
  // Existing ancestor borrowing is not re-judged when a new claim fits
  // its own reservation. Do not invent a room <= global-unreserved rule.
  const grandfathered = { ...p, line_room: '4', line: [{ station: 'build', holds: '4', drawn: '0' },
    { station: 'company', holds: '4', drawn: '1', reserved: { build: '4' } }] };
  const stations = [...raw.station_rows.map((s) => s.name === 'build' ? { ...s, allocation: { 'robots:test': '4' } } : s),
    { id: 'other-id', name: 'other', parent: 'root', status: 'active', version: 1 }];
  const claims = raw.claims.map((h) => ({ ...h, claim: { ...h.claim,
    observed: [{ pool: 'robots:test', levels: [{ station: 'other' }] }],
  } }));
  expect(parseCapacity({ ...raw, pools: [grandfathered], station_rows: stations, claims }, 'build').pools[0])
    .toMatchObject({ room: '4', unreserved: '3' });
});
