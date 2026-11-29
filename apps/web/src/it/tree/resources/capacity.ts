import { parsePools, type PoolRow, type UnitClaim } from './resources';
import { parseTree, subtree, type StationTree } from '../station-tree';

export type PoolReading = Readonly<{ name: string; unit: string; capacity: string | null; held: string; unreserved: string | null; room: string | null; why: string | null;
  levels: ReadonlyArray<Readonly<{ station: string; holds: string; drawn: string }>> }>;
export type HolderReading = Readonly<{ id: string; job: string; executor: string; run: string | null; runBasis: string; allocations: ReadonlyArray<Readonly<{ pool: string; amount: string }>> }>;
export type CapacityReading = Readonly<{ at: string; station: string; pools: ReadonlyArray<PoolReading>; poolRows: ReadonlyArray<PoolRow>; claims: ReadonlyArray<UnitClaim>; holders: ReadonlyArray<HolderReading>; stock: ReadonlyArray<Readonly<{ pool: string; amount: string; holder: string; job: string }>>; stations: ReadonlyArray<Readonly<Record<string, unknown>>> }>;

type Obj = Readonly<Record<string, unknown>>;
const fail = (why: string): never => { throw new Error(`reservation reading: ${why}`); };
const object = (v: unknown): Obj => v !== null && typeof v === 'object' && !Array.isArray(v) ? v as Obj : fail('expected an object');
const text = (v: unknown): string => typeof v === 'string' && v.length > 0 && v.length <= 512 ? v : fail('missing or oversized identity');
const nullableText = (v: unknown): string | null => v === null || v === undefined ? null : text(v);
const amount = (v: unknown): string => typeof v === 'string' && v.length <= 64 && /^\d+(?:\.\d+)?$/.test(v) ? v : fail('invalid exact quantity');
const nullableAmount = (v: unknown): string | null => v === null ? null : amount(v);
const rows = (v: unknown): ReadonlyArray<unknown> => Array.isArray(v) && v.length <= 4096 ? v : fail('missing or over-budget rows');
const count = (v: unknown, list: ReadonlyArray<unknown>): void => { if (!Number.isSafeInteger(v) || v !== list.length) fail('incomplete row count'); };
function unique(values: ReadonlyArray<string>): void { if (new Set(values).size !== values.length) fail('duplicate identity'); }

function claimOf(raw: unknown): UnitClaim {
  const c = object(raw);
  if (![1, 2, 3].includes(c.version as number)) fail('unknown claim version');
  const observed = rows(c.observed).map(object);
  unique(observed.map((o) => text(o.pool)));
  const draws = rows(c.allocations).map((raw) => {
    const a = object(raw);
    const pool = text(a.pool);
    const observation = observed.find((o) => o.pool === pool);
    const levels = observation?.levels === undefined ? [] : rows(observation.levels);
    const station = levels.length > 0 ? text(object(levels[0]).station)
      : observation?.share === undefined || observation.share === null ? null : text(object(observation.share).station);
    return { pool, amount: Number(amount(a.amount)), station };
  });
  unique(draws.map((d) => d.pool));
  const stations = [...new Set(draws.map((d) => d.station))];
  return { key: text(c.id), jobId: text(c.job_id), holder: text(c.holder), workflowKind: text(c.workflow_kind),
    since: nullableText(c.claimed_at), station: stations.length === 1 ? stations[0] ?? null : null, draws };
}

// Equality checking the wire totals is not an admission calculation. Preserve
// decimal precision here as well as on the display.
function balanced(capacity: string, held: string, free: string | null): boolean {
  const parts = [capacity, held, free ?? '0'].map((v) => v.split('.'));
  const scale = Math.max(...parts.map((p) => p[1]?.length ?? 0));
  const values = parts.map((p) => BigInt(`${p[0]}${(p[1] ?? '').padEnd(scale, '0')}`));
  const difference = values[0]! - values[1]!;
  return difference < 0n ? free === null : free !== null && difference === values[2];
}

/** Decode one complete ledger read. Quantities shown to the operator stay
 * decimal strings; the geometry alone uses approximate numeric placement. */
export function parseCapacity(raw: unknown, station: string): CapacityReading {
  const r = object(raw);
  if (r.basis !== 'current-reservation-ledger' || r.complete !== true
    || !['read-only-repeatable-read; claim-ledger-and-registries-in-one-database', 'shared-jobs-and-pools-locks; immutable-claim-station-configuration'].includes(String(r.consistency))) fail('unknown or partial snapshot basis');
  if (r.station !== station) fail('the response names another station');
  const at = text(r.read_finished_at);
  if (!/^\d{4}-\d\d-\d\dT/.test(at) || !Number.isFinite(Date.parse(at))) fail('invalid read time');
  if (r.physical_use !== null) fail('unknown physical observation contract');
  const stations = rows(r.station_rows).map(object);
  unique(stations.map((s) => text(s.name)));
  unique(stations.map((s) => text(s.id)));
  if (stations.some((s) => !Number.isSafeInteger(s.version) || Number(s.version) < 1 || !['active', 'retired', 'draft'].includes(String(s.status)))) fail('unknown station declaration');
  const active = stations.filter((s) => s.status === 'active');
  if (active.filter((s) => s.parent === null || s.parent === undefined).length !== 1) fail('ambiguous station root');
  for (const start of active) {
    const seen = new Set<string>();
    let current: Obj | undefined = start;
    while (current !== undefined) {
      const id = text(current.id);
      if (seen.has(id)) fail('cyclic station ancestry');
      seen.add(id);
      if (current.parent === null || current.parent === undefined) break;
      const parent = text(current.parent);
      current = active.find((s) => s.id === parent);
      if (current === undefined) fail('incomplete station ancestry');
    }
  }
  if (!stations.some((s) => s.name === station && s.status === 'active')) fail('selected station is not in the snapshot');
  const poolWire = rows(r.pools);
  const holderWire = rows(r.claims);
  const stockWire = rows(r.stock_obligations);
  count(r.total_pools, poolWire); count(r.total_claims, holderWire); count(r.total_stock_obligations, stockWire);
  const pools = poolWire.map((raw): PoolReading => {
    const p = object(raw);
    const name = text(p.pool_key);
    const declared = p.pool === null ? null : object(p.pool);
    if (declared !== null && (declared.name !== name || !Number.isSafeInteger(declared.version) || Number(declared.version) < 1
      || declared.status !== 'active' || !['flow', 'stock'].includes(String(declared.kind))
      || (declared.shape !== undefined && !['capacity', 'stock', 'rate'].includes(String(declared.shape))))) fail('contradictory pool declaration');
    const cap = declared === null ? null : object(declared.capacity);
    const capacity = cap?.state === 'configured' ? amount(cap.amount) : cap?.state === 'unknown' || cap === null ? null : fail('unknown capacity state');
    const held = amount(p.held);
    const unreserved = nullableAmount(p.unreserved);
    const room = nullableAmount(p.line_room);
    const why = nullableText(p.unavailable);
    if (why !== null && !['capacity-unknown', 'pool-declaration-unavailable', 'held-exceeds-capacity', 'station-line-unavailable'].includes(why)) fail('unknown unavailability reason');
    if (capacity !== null && !balanced(capacity, held, unreserved)) fail('inconsistent ledger quantities');
    if ((unreserved === null || room === null) && why === null) fail('unexplained unavailable quantity');
    if (capacity === null && (unreserved !== null || room !== null || why === null)) fail('unknown capacity answered as free');
    const line = rows(p.line).map(object);
    unique(line.map((l) => text(l.station)));
    for (let i = 0; i < line.length; i++) {
      const level = line[i]!;
      const row = active.find((s) => s.name === text(level.station)) ?? fail('unknown station line');
      if (i > 0 && active.find((s) => s.name === line[i - 1]!.station)?.parent !== row.id) fail('mixed station line');
      amount(level.holds); amount(level.drawn);
    }
    if (room !== null && (line.length === 0 || line[0]?.station !== station)) fail('room belongs to another station line');
    if (line.length > 0 && active.find((s) => s.name === line[line.length - 1]!.station)?.parent != null) fail('incomplete station line');
    if (capacity !== null && line.length > 0 && !balanced(capacity, '0', amount(line[line.length - 1]!.holds)))
      fail('root line and pool capacity differ');
    const levels = line.map((l) => ({ station: text(l.station), holds: amount(l.holds), drawn: amount(l.drawn) }));
    return { name, unit: declared === null ? '' : text(declared.unit), capacity, held, unreserved, room, why, levels };
  });
  unique(pools.map((p) => p.name));
  const claims = holderWire.map((raw) => {
    const h = object(raw);
    if (!['claim-packet', 'step-edge', 'not-recorded'].includes(String(h.run_basis))) fail('unknown run provenance');
    if ((h.run_basis === 'not-recorded') !== (h.run === null)) fail('contradictory run provenance');
    nullableText(h.run);
    return claimOf(h.claim);
  });
  unique(claims.map((c) => c.key));
  if (claims.some((c) => c.draws.some((d) => !pools.some((p) => p.name === d.pool)))) fail('holder pool absent from snapshot');
  const holders = holderWire.map((raw): HolderReading => {
    const h = object(raw); const c = object(h.claim);
    return { id: text(c.id), job: text(c.job_id), executor: text(c.holder), run: nullableText(h.run), runBasis: text(h.run_basis),
      allocations: rows(c.allocations).map((raw) => { const a = object(raw); return { pool: text(a.pool), amount: amount(a.amount) }; }) };
  });
  const stock = stockWire.map((raw) => {
    const s = object(raw); const claim = claimOf(s.claim); const allocation = object(s.allocation);
    if (s.returned_by !== null) fail('returned stock appears outstanding');
    return { pool: text(allocation.pool), amount: amount(allocation.amount), holder: claim.holder!, job: claim.jobId! };
  });
  return { at, station, pools, poolRows: parsePools(poolWire.flatMap((p) => object(p).pool === null ? [] : [object(p).pool])), claims, holders, stock, stations };
}

/** Placement is subordinate to the same snapshot's station rows. A changed
 * layout is unavailable rather than a smaller, apparently idle floor. */
export function capacityClaims(reading: CapacityReading, tree: StationTree): ReadonlyArray<UnitClaim> {
  const inside = subtree(tree, reading.station);
  if (reading.stations.filter((s) => s.status === 'active').length !== tree.nodes.length) fail('station layout and reservation snapshot differ');
  // Reuse the registry's canonical wire decoder, including its compatibility
  // fields. Machine provisioning and page addresses are not in this ledger
  // read; carry those labels, while checking all station geometry against
  // the same snapshot rows and their derived child lists.
  const layout = parseTree({ data: tree.nodes.map((node) => {
    const row = reading.stations.find((s) => s.name === node.name && s.status === 'active') ?? fail('station layout and reservation snapshot differ');
    return { station: row, address: node.address, depth: node.depth, machines: node.machines,
      children: reading.stations.filter((s) => s.status === 'active' && s.parent === row.id).map((s) => text(s.name)).sort() };
  }) });
  if (JSON.stringify(layout.nodes) !== JSON.stringify(tree.nodes)) fail('station layout and reservation snapshot differ');
  return reading.claims.flatMap((c) => {
    if (c.draws.some((d) => d.station === null || !tree.byName.has(d.station))
      || new Set(c.draws.map((d) => d.station)).size > 1) fail('holder placement is incomplete or spans stations');
    const draws = c.draws.filter((d) => d.station === null || inside.has(d.station));
    return draws.length === 0 ? [] : [{ ...c, draws }];
  });
}

export function acceptCapacity(previous: CapacityReading | null, next: CapacityReading): CapacityReading {
  if (previous !== null && (previous.station !== next.station || Date.parse(next.at) < Date.parse(previous.at))) fail('stale or other-station response');
  return next;
}
