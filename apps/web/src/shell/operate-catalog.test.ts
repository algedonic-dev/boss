import { expect, test } from 'bun:test';
import { ROUTE_CATALOG, STATION } from './nav-catalog';
import { sidebarOf } from './station-trail';
import { parseRoute } from '../router';
import { ROUTES, RETIRED_ROUTES } from '../../tests/mocked/_routes';
import { ADDRESSES, pageAt } from '../../tests/fixtures/station-tree';

// The audit log and Performance were the Operate tabs of the IT tab
// strip; since backlog 92bfcb04 (IT retiring as a department, design
// df0ecd8b) they are rows of the Operations sidebar, the station that
// hosts them. A served page must reach the page-audit catalog as well
// as the browser crawl (e52e3017), so the roster is the Operations
// station's own sidebar, read the way the shell renders it.
const operations = sidebarOf({ kind: 'station', id: STATION.operations }, ADDRESSES);
const rows = operations.kind === 'ready' ? operations.items.map((row) => row.id) : [];
const catalog = Object.values(ROUTE_CATALOG);

test('the Operations sidebar carries the audit log and Performance', () => {
  expect(operations.kind).toBe('ready');
  expect(rows).toContain('system-monitoring');
  expect(rows).toContain('system-performance');
});

for (const id of ['system-monitoring', 'system-performance'] as const) {
  test(`served page ${id} is Operations' own, audited and crawled`, () => {
    const entry = ROUTE_CATALOG[id];
    expect(entry.owner).toBe('operations');
    expect(entry.host).toBe(STATION.operations);
    expect(parseRoute(pageAt(id), '', ADDRESSES).kind).not.toBe('notFound');
    expect(ROUTES).toContain(pageAt(id));
  });
}

test('retired Yard status, Conductor, Incidents, Atlas and Bottlenecks stay retired', () => {
  for (const path of [
    '/it/operate/yard-status', '/it/operate/conductor',
    // design 01fa5bdf step 1
    '/it/operate', '/it/operate/atlas', '/it/operate/bottlenecks',
  ]) {
    expect({ path, retired: RETIRED_ROUTES.includes(path) }).toEqual({ path, retired: true });
    expect({ path, crawled: ROUTES.includes(path) }).toEqual({ path, crawled: false });
    expect({ path, catalogued: catalog.some((row) => row.path === path) }).toEqual({ path, catalogued: false });
    expect({ path, route: parseRoute(path, '', ADDRESSES).kind }).toEqual({ path, route: 'notFound' });
  }
});
