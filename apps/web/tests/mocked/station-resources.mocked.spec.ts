// A STATION'S RESOURCES VIEW (backlog 87575d69, car C of David's station
// visuals, 2026-11-19), against MOCKED live reads: the tree, the pools,
// the open claims, the load and each counted pool's claim line. The pure
// rules are pinned in src/it/tree/resources/resources.test.ts; this pins
// the page — the Work / Resources toggle both ways, units drawn where the
// claims hold them and idle ones in the rail as lendable, the gate seats
// inside their station, each station's pressure in words, the robots'
// budget said plainly unread, and a stream that ends said rather than
// silent.

import { expect, test, type Page, type Route } from './_test';
import { TREE_ROWS, claimsRead, heldClaim, stationList, stationLoad, treeRead } from '../fixtures/station-tree';
import { STATIONS_LOAD, installSmokeMocks } from './_smokeMocks';

const STATIONS = /\/api\/stations(\?|$)/;
const CLAIMS = /\/api\/claims(\?|$)/;
const WAITING = /\/api\/claims\/waiting\?/;
const POOLS = /\/api\/pools$/;
const STREAM = /\/api\/events\/stream/;

const json = (r: Route, b: unknown, status = 200) =>
  r.fulfill({ status, contentType: 'application/json', body: JSON.stringify(b) });

/** The fixture tree with engineering holding three opus slots and a
 *  `build` room holding all three. */
const ROWS = [
  ...TREE_ROWS.map((r) => (r.name === 'engineering' ? { ...r, allocation: { ...r.allocation, 'robots:opus': '3' } } : r)),
  { name: 'build', parent: 'engineering', allocation: { 'robots:opus': '3' } },
];

const POOL_ROWS = [
  { name: 'robots:opus', version: 2, status: 'active', unit: 'slot', kind: 'flow', shape: 'capacity', capacity: { state: 'configured', amount: '6' } },
  { name: 'host:w-1', version: 3, status: 'active', unit: 'vCPU', kind: 'flow', shape: 'capacity', capacity: { state: 'configured', amount: '32' } },
  { name: 'budget:robots', version: 2, status: 'active', unit: 'USD/h', kind: 'flow', shape: 'rate', capacity: { state: 'unknown' },
    capacity_from: 'no reader sums the robots hourly budgets yet' },
];

const RUN = heldClaim('j-run', 'build', {
  allocations: [{ pool: 'robots:opus', version: 2, amount: '1' }, { pool: 'host:w-1', version: 3, amount: '2.5' }],
  resource_acquisition: { workflow_kind: 'agent-run', bill: { host: { node: 'w-1', station: 'engineering' } } },
});

async function mocks(page: Page): Promise<void> {
  await installSmokeMocks(page);
  await page.route(STATIONS, (r) => {
    const under = new URL(r.request().url()).searchParams.get('under');
    return under === null ? json(r, stationList()) : json(r, treeRead('company', ROWS));
  });
  await page.route(STATIONS_LOAD, (r) => json(r, stationLoad()));
  await page.route(POOLS, (r) => json(r, POOL_ROWS));
  await page.route(CLAIMS, (r) => json(r, claimsRead([RUN, heldClaim('j-gate', 'gates', { holder: 'automation:gate-runner', executor_kind: 'automaton' })])));
  await page.route(WAITING, (r) => json(r, { pool: new URL(r.request().url()).searchParams.get('pool'), line: [] }));
  // 204 tells an EventSource never to reconnect: the stream has ended.
  await page.route(STREAM, (r) => r.fulfill({ status: 204, body: '' }));
}

const snapshot = () => ({
  basis: 'current-reservation-ledger', consistency: 'read-only-repeatable-read; claim-ledger-and-registries-in-one-database',
  complete: true, station: 'engineering', read_finished_at: '2026-11-23T01:00:00Z', physical_use: null,
  station_rows: treeRead('company', ROWS).data.map((n) => n.station),
  pools: POOL_ROWS.map((pool) => ({ pool_key: pool.name, pool, held: pool.name === 'robots:opus' ? '1' : '0',
    unreserved: pool.capacity.state === 'unknown' ? null : pool.name === 'robots:opus' ? '5' : '32',
    unavailable: pool.capacity.state === 'unknown' ? 'capacity-unknown' : null,
    line: pool.capacity.state === 'unknown' ? [] : [{ station: 'engineering', holds: '3', drawn: '1' },
      { station: 'company', holds: pool.name === 'host:w-1' ? '32' : '6', drawn: pool.name === 'robots:opus' ? '1' : '0' }],
    line_room: pool.capacity.state === 'unknown' ? null : '2' })),
  total_pools: POOL_ROWS.length, total_claims: 1, total_stock_obligations: 0, stock_obligations: [],
  claims: [{ run: 'j-run', run_basis: 'claim-packet', claim: {
    version: 3, id: 'fixture-claim', job_id: 'j-run', step_id: 'fixture-step', holder: 'fixture-executor', workflow_kind: 'agent-run',
    allocations: [{ pool: 'robots:opus', amount: '1', version: 2, reserved: '1', borrowed: '0' }],
    observed: [{ pool: 'robots:opus', levels: [{ station: 'build' }] }], claimed_at: '2026-11-23T00:59:00Z',
  } }],
});
const CAPACITY = /\/api\/claims\/capacity\?/;

test('one authoritative reading shows reservations and holders without calling them runnable slots', async ({ page }) => {
  await mocks(page);
  await page.route(CAPACITY, (r) => json(r, snapshot()));
  // Independent legacy reads must not supply these figures.
  await page.route(POOLS, (r) => json(r, [], 503));
  await page.route(CLAIMS, (r) => json(r, {}, 503));
  await page.goto('/tree/engineering/resources');
  const root = page.locator('[data-resources="engineering"]');
  await expect(root.locator('[data-capacity-reading]')).toContainText('current reservation ledger');
  await expect(root.locator('[data-pool="robots:opus"]')).toContainText('1 held');
  await expect(root.locator('[data-pool="robots:opus"]')).toContainText('5 unreserved globally');
  await expect(root.locator('[data-pool="robots:opus"]')).toContainText('2 station line room');
  await expect(root.locator('[data-capacity-reading]')).toContainText('Physical use and executor account availability are not measured');
  await expect(root.locator('[data-holder="fixture-claim"]')).toContainText('fixture-executor');
  await expect(root.locator('[data-pool="budget:robots"]')).toContainText('unknown');
  await expect(root.locator('[data-unit][data-lendable="true"]')).toHaveCount(0);
  await expect(root.locator('[data-unit^="robots:opus#"]')).toHaveCount(3);
  await root.locator('[data-view-toggle] a[data-view="work"]').click();
  await expect(page.locator('[data-station-page="engineering"]')).toBeVisible();
});

test('an incomplete reading shows no availability or idle units', async ({ page }) => {
  await mocks(page);
  await page.route(CAPACITY, (r) => json(r, { ...snapshot(), complete: false }));
  await page.goto('/tree/engineering/resources');
  await expect(page.locator('[data-resources-failed="capacity"]')).toBeVisible();
  await expect(page.locator('[data-pool]')).toHaveCount(0);
  await expect(page.locator('[data-unit]')).toHaveCount(0);
});

test('a failed refresh retains the timestamp and explicitly marks the reading stale', async ({ page }) => {
  await mocks(page);
  let reads = 0;
  await page.route(CAPACITY, (r) => ++reads === 1 ? json(r, snapshot()) : json(r, {}, 503));
  await page.clock.install();
  await page.goto('/tree/engineering/resources');
  await expect(page.locator('[data-capacity-reading]')).toBeVisible();
  await page.clock.fastForward(21_000);
  await expect(page.locator('[data-capacity-stale]')).toContainText('HTTP 503');
  await expect(page.locator('[data-capacity-reading]')).toContainText('2026-11-23');
  await expect(page.locator('[data-pool="robots:opus"]')).toContainText('5 unreserved globally');
});

test('a mixed station layout keeps the ledger and draws no idle positions', async ({ page }) => {
  await mocks(page);
  const raw = snapshot();
  await page.route(CAPACITY, (r) => json(r, { ...raw, station_rows: raw.station_rows.map((s) => s.name === 'engineering' ? { ...s, allocation: { 'robots:opus': '0' } } : s) }));
  await page.goto('/tree/engineering/resources');
  await expect(page.locator('[data-pool="robots:opus"]')).toContainText('5 unreserved globally');
  await expect(page.locator('[data-layout-unavailable]')).toContainText('differ');
  await expect(page.locator('[data-unit]')).toHaveCount(0);
});
