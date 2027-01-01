// The opener's plan: order, idempotence, department mapping, and the
// door's contract — against a stubbed API, never the system of record.

import { describe, expect, it } from 'bun:test';
import { ROUTE_CATALOG, type NavItem } from '../src/shell/nav-catalog';
import { addressesOf, pagePath } from '../src/shell/page-address';
import { parseTree } from '../src/it/tree/station-tree';
import { stationList, treeRead } from '../tests/fixtures/station-tree';
import {
  type Api,
  type ExistingAudit,
  FIRST_DEPARTMENTS,
  STATION_OWNERS,
  HOME_DEPARTMENT,
  actorId,
  catalogRoutes,
  existingAudits,
  marchOrder,
  openAll,
  packetFor,
  plan,
  resolvedCatalog,
  routeByName,
  treeAddresses,
} from './open-page-audits';

// The catalog as the shipped tree places it (backlog 0bc2eb68: a hosted
// page's route is its host station's address plus its slug).
const AT = addressesOf(parseTree(treeRead()));
const CATALOG = resolvedCatalog(AT);
// The pages IT built, owned by Engineering and Operations since backlog
// 92bfcb04: audited under `it`, and the march's tail.
const IT_ROUTES = new Set(Object.values(ROUTE_CATALOG).filter((e) => e.owner !== undefined && STATION_OWNERS.has(e.owner)).map((e) => pagePath(e as NavItem, AT) ?? `unplaced:${e.id}`));

describe('the roster is the catalog', () => {
  it('one audit per catalogued path, once, and nothing the catalog does not list', () => {
    const routes = catalogRoutes(CATALOG);
    const paths = routes.map((r) => r.route);
    expect(new Set(paths).size).toBe(paths.length);
    const catalogued = new Set(Object.values(ROUTE_CATALOG).map((e) => pagePath(e as NavItem, AT) ?? `unplaced:${e.id}`));
    expect(new Set(paths)).toEqual(catalogued);
    // The equality above holds the complete roster. A second literal
    // count drifted when two served tabs joined it (e52e3017).
    expect(catalogued.size).toBeGreaterThan(0);
  });

  it('new catalog entries join the march while aliases keep the first entry', () => {
    expect(catalogRoutes({
      first: { path: '/fixture/page', label: 'First', owner: 'fixture' },
      alias: { path: '/fixture/page', label: 'Alias', owner: 'other' },
      added: { path: '/fixture/added', label: 'Added', owner: 'other' },
    })).toEqual([
      { route: '/fixture/page', label: 'First', department: 'fixture' },
      { route: '/fixture/added', label: 'Added', department: 'other' },
    ]);
  });

  it('a parameterised catalog path is a page the march audits', () => {
    // The rule editor carries all four rule writes and was reached by
    // 66+ links, and the roster dropped every path with a `:` in it —
    // so giving it a catalog path alone would still leave it unaudited
    // (backlog 3071e235). Its path is the pattern surface-opens records.
    const editor = '/engineering/registry/rules/:ruleName';
    expect(catalogRoutes(CATALOG).filter((r) => r.route === editor)).toEqual([
      { route: editor, department: 'it', label: 'Dispatcher rule — editor' },
    ]);
    expect(routeByName(editor, CATALOG)?.route).toBe(editor);
    expect(marchOrder(CATALOG).map((r) => r.route)).toContain(editor);
  });

  it('the department is the owner the catalog assigns, and Home is IT', () => {
    const by = new Map(catalogRoutes(CATALOG).map((r) => [r.route, r.department]));
    // /ux/support and /ux/sales went with step 1 of design 01fa5bdf;
    // Sales owns the watchlist now.
    expect(by.has('/ux/support')).toBe(false);
    expect(by.get('/watchlist')).toBe('sales');
    expect(by.get('/finance/vendors')).toBe('finance');
    expect(by.get('/engineering/architecture')).toBe('it');
    // The /it spelling of a hosted page is no route at all now.
    expect(by.has('/it/design')).toBe(false);
    // f7f515ee: retiring Views removes it from the audit march too;
    // it is neither a relocated Home page nor an alias.
    expect(by.has('/ux/views')).toBe(false);
    expect(by.has('/views')).toBe(false);
    for (const home of ['/me', '/me/inbox', '/me/calendar', '/engineering/manual']) {
      expect(by.get(home), home).toBe(HOME_DEPARTMENT);
    }
    // The jobs list went with step 1 of design 01fa5bdf: no audit marches to it.
    expect(by.has('/ux/jobs')).toBe(false);
    // Every department is a code the catalog's `owner` names, so the
    // readiness read has something to answer for — never `home`.
    expect([...new Set(by.values())]).not.toContain('home');
  });
});

describe('the march order', () => {
  it('walks the departments whose first protocols land first, others next, Home, then IT', () => {
    const order = marchOrder(CATALOG);
    const depts = order.map((r) => r.department);
    // The decided head, in the decided order, each department's routes
    // contiguous.
    const firstSeen = (d: string) => depts.indexOf(d);
    const present = FIRST_DEPARTMENTS.filter((d) => depts.includes(d));
    // Support and Marketing own no page since step 1 of design 01fa5bdf.
    expect(present).toEqual(['sales', 'finance']);
    for (let i = 1; i < present.length; i += 1) {
      expect(firstSeen(present[i]!)).toBeGreaterThan(firstSeen(present[i - 1]!));
    }
    expect(order[0]!.route).toBe('/watchlist');
    // Nothing from the head appears after a department outside it.
    const lastHead = Math.max(...present.map((d) => depts.lastIndexOf(d)));
    const firstOther = depts.findIndex((d) => !FIRST_DEPARTMENTS.includes(d));
    expect(firstOther).toBeGreaterThan(lastHead);
    // The pages IT built are the tail, and Home's sit just before them.
    expect(IT_ROUTES.size).toBeGreaterThan(0);
    const its = order.filter((r) => IT_ROUTES.has(r.route));
    expect(order.slice(-its.length)).toEqual(its);
    const homes = order.filter((r) => r.department === HOME_DEPARTMENT && !IT_ROUTES.has(r.route));
    expect(order.slice(-its.length - homes.length, -its.length)).toEqual(homes);
    expect(homes.map((h) => h.route)).toContain('/me/inbox');
  });

  it('is stable within a department: catalog order', () => {
    const sales = marchOrder(CATALOG)
      .filter((r) => r.department === 'sales')
      .map((r) => r.route);
    const catalogSales = Object.values(ROUTE_CATALOG)
      .filter((e) => e.owner === 'sales')
      .map((e) => pagePath(e as NavItem, AT) ?? `unplaced:${e.id}`);
    expect(sales).toEqual(catalogSales);
  });
});

describe('idempotence', () => {
  const routes = [
    { route: '/ux/support', department: 'support', label: 'Support' },
    { route: '/ux/sales', department: 'sales', label: 'Sales pipeline' },
    { route: '/it', department: 'it', label: 'Train Yard' },
  ] as const;
  const existing = (status: string, route: string, outcome?: string): ExistingAudit => ({
    status,
    metadata: outcome === undefined ? { route } : { route, outcome },
  });

  it('skips a route with an open packet and one closed audited; a withdrawn one does not block', () => {
    const p = plan(routes, [
      existing('open', '/ux/support'),
      existing('closed', '/ux/sales', 'audited'),
      existing('closed', '/it', 'withdrawn'),
    ]);
    expect(p.open.map((r) => r.route)).toEqual(['/it']);
    expect(p.skipped).toEqual([
      { route: '/ux/support', why: 'a page-audit is open' },
      { route: '/ux/sales', why: 'already audited' },
    ]);
  });

  it('opens everything on an empty system of record, in order', () => {
    const p = plan(routes, []);
    expect(p.open.map((r) => r.route)).toEqual(['/ux/support', '/ux/sales', '/it']);
    expect(p.skipped).toEqual([]);
  });

  it('ignores a packet whose metadata names no route', () => {
    const p = plan(routes, [{ status: 'open', metadata: {} }]);
    expect(p.open).toHaveLength(3);
  });

  it('reads every page of existing packets, not the first', async () => {
    const all = [
      existing('open', '/ux/support'),
      existing('open', '/ux/sales'),
      existing('closed', '/it', 'audited'),
    ];
    const asked: string[] = [];
    const api: Api = {
      get: async (path) => {
        asked.push(path);
        const offset = Number(new URL(`http://x${path}`).searchParams.get('offset'));
        return { data: all.slice(offset, offset + 2), total: all.length };
      },
      post: async () => {
        throw new Error('not a write');
      },
    };
    const rows = await existingAudits(api, 2);
    expect(rows).toEqual(all);
    expect(asked).toEqual([
      '/api/jobs?kind=page-audit&limit=2&offset=0',
      '/api/jobs?kind=page-audit&limit=2&offset=2',
    ]);
  });
});

describe('one route by name', () => {
  it('answers a catalogued path, and a department jobs view by its code', () => {
    expect(routeByName('/finance/vendors', CATALOG)).toEqual({
      route: '/finance/vendors',
      department: 'finance',
      label: 'Vendors',
    });
    // Removed with step 1 of design 01fa5bdf: not a page to audit.
    expect(routeByName('/ux/support', CATALOG)).toBeUndefined();
    expect(routeByName('/sales/jobs', CATALOG)).toEqual({
      route: '/sales/jobs',
      department: 'sales',
      label: 'sales jobs view',
    });
    expect(routeByName('/front%20of%20house/jobs', CATALOG)?.department).toBe('front of house');
    // Retired with car 2 of design 8c3e9599, no alias: not a page to audit.
    expect(routeByName('/ux/departments/sales', CATALOG)).toBeUndefined();
    expect(routeByName('//jobs', CATALOG)).toBeUndefined();
    expect(routeByName('/ux/nowhere', CATALOG)).toBeUndefined();
  });
});

describe('the packet and the door', () => {
  it('the body carries the route as Subject and as metadata beside its department, owned by the actor', () => {
    const body = packetFor({ route: '/ux/support', department: 'support', label: 'Support' }, 'emp-david');
    expect(body).toEqual({
      kind: 'page-audit',
      title: 'Page audit: /ux/support — Support (support)',
      tags: [],
      subject: { id: '/ux/support', subject_kind: 'custom' },
      owner_id: 'emp-david',
      status: 'open',
      priority: 'standard',
      metadata: { route: '/ux/support', department: 'support' },
    });
  });

  it('opens in order, reads each packet back, and refuses to call a create with no id opened', async () => {
    const posted: string[] = [];
    const api: Api = {
      get: async (path) => ({ id: path.replace('/api/jobs/', '') }),
      post: async (_path, body) => {
        posted.push((body as { metadata: { route: string } }).metadata.route);
        return { id: `id-${posted.length}` };
      },
    };
    const lines: string[] = [];
    const ids = await openAll(
      api,
      [
        { route: '/ux/support', department: 'support', label: 'Support' },
        { route: '/it', department: 'it', label: 'Train Yard' },
      ],
      'emp-david',
      (l) => lines.push(l),
    );
    expect(ids).toEqual(['id-1', 'id-2']);
    expect(posted).toEqual(['/ux/support', '/it']);
    expect(lines[0]).toContain('/ux/support');

    const hollow: Api = { get: api.get, post: async () => ({}) };
    await expect(
      openAll(hollow, [{ route: '/it', department: 'it', label: 'Train Yard' }], 'emp-david', () => {}),
    ).rejects.toThrow('returned no id');
  });

  it('names the actor by the door\'s rule: BOSS_ACTOR, else the actor file, and blank is not an answer', () => {
    expect(actorId({ BOSS_ACTOR: ' emp-david ' })).toBe('emp-david');
    expect(actorId({ BOSS_ACTOR: '  ', HOME: '/h' }, (p) => (p === '/h/.config/boss/actor' ? 'agent:x\n' : undefined))).toBe('agent:x');
    expect(actorId({ HOME: '/h' }, () => undefined)).toBeUndefined();
    expect(actorId({ HOME: '/h' }, () => '\n')).toBeUndefined();
    expect(actorId({ BOSS_ACTOR_FILE: '/f' }, (p) => (p === '/f' ? 'emp-a' : undefined))).toBe('emp-a');
  });
});

describe('the routes are read against the live tree', () => {
  it('reads the rows, then the tree under the root, through the door', async () => {
    const asked: string[] = [];
    const api: Api = {
      get: async (path) => {
        asked.push(path);
        return path === '/api/stations' ? stationList() : treeRead();
      },
      post: async () => null,
    };
    expect(await treeAddresses(api)).toEqual(AT);
    expect(asked[0]).toBe('/api/stations');
    expect(asked[1]).toStartWith('/api/stations?under=');
  });

  it('a refused read plans nothing: the failed arm, naming why', async () => {
    const api: Api = {
      get: async () => {
        throw new Error('boss-api GET /api/stations failed (exit 1): HTTP:403');
      },
      post: async () => null,
    };
    expect(await treeAddresses(api)).toEqual({ kind: 'failed', why: 'boss-api GET /api/stations failed (exit 1): HTTP:403' });
  });

  it('a page whose host the tree does not hold has no route to audit', () => {
    const without = resolvedCatalog({ kind: 'ready', stations: [] });
    expect(Object.values(without).map((e) => e.path).sort()).toEqual(['/me', '/me/calendar', '/me/inbox']);
  });
});
