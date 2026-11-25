// Every section id `sectionForRoute` produces must resolve in
// ROUTE_CATALOG — that key is what highlights the sidebar row and what
// `appForSection` uses to pick the app tab. A value that misses the
// catalog silently renders the page under Home chrome: right content,
// wrong app, no error.
//
// The route→section half of this fact is enforced at typecheck time
// (`Record<Route['kind'], string>` refuses a missing kind). This file
// pins the other half, which was unpinned and drifted: the IT tab's
// own landing page (/it/operate/audit) rendered under Home chrome
// because the section id was the camelCase route kind rather than the
// kebab-case catalog key. Reported as "I just clicked on the IT app
// and it is showing me still in home" (CLAUDE.md §9a).

import { describe, expect, test } from 'bun:test';
import * as sectionsModule from './sections';
import {
  DYNAMIC_APP_SECTIONS,
  HOME_CHROME_SECTIONS,
  ROUTE_KINDS,
  SECTIONS_PRODUCED,
  appForRoute,
  moduleForRoute,
  sectionForRoute,
  withRoster,
  withManifest,
} from './sections';
import { ROUTE_CATALOG, appForSection } from './nav-catalog';
import type { Route } from '../router';

const catalogKeys = new Set(Object.keys(ROUTE_CATALOG));
// Every section a route can light. sections.ts derives it, so this file
// does not know how many answers there are.
const sections = SECTIONS_PRODUCED;

describe('one reader answers which row a route lights', () => {
  test('the kind-keyed map is not a public answer', () => {
    // Backlog c6f91515 (2026-09-20): once a row depends on a route
    // PARAMETER, a kind-keyed map answers plausibly and wrongly — both
    // retired yards would light the Train Yard's row, and nothing
    // errors. So the map is private to sections.ts, and
    // `sectionForRoute` is the one place to look. Re-exporting it (or
    // the region map beside it) hands the next author the wrong half.
    const exported = Object.keys(sectionsModule);
    expect(exported).not.toContain('SECTION_FOR_ROUTE');
    expect(exported).not.toContain('SECTION_FOR_KIND');
    expect(exported).not.toContain('REGION_SECTIONS');
  });

  test('every section produced is one some route lights', () => {
    // SECTIONS_PRODUCED is derived, not listed: each entry must be
    // reachable through the reader, or it is a ghost the pins below
    // would count as covered.
    const lit = new Set(ROUTE_KINDS.map((kind) => sectionForRoute({ kind } as Route)));
    expect([...sections].filter((s) => !lit.has(s)).sort()).toEqual([]);
  });
});

describe('sections resolve in the nav catalog', () => {
  test('every section id is a catalog key or a documented exception', () => {
    const unresolved = [...sections]
      .filter(
        (s) => !catalogKeys.has(s) && !HOME_CHROME_SECTIONS.has(s) && !DYNAMIC_APP_SECTIONS.has(s),
      )
      .sort();
    expect(
      unresolved,
      'these section ids miss ROUTE_CATALOG, so their pages render under the ' +
        'Home chrome with no sidebar highlight — use the catalog key, or add a ' +
        'HOME_CHROME_SECTIONS entry with the reason the surface has no app',
    ).toEqual([]);
  });

  test('a dynamic-app section is not also a catalog key, and is still produced', () => {
    // Two answers to "which app" — the route's and the catalog's —
    // is the drift this file exists to refuse. A dynamic section has
    // exactly one: the route's.
    const both = [...DYNAMIC_APP_SECTIONS.keys()].filter((s) => catalogKeys.has(s));
    expect(both).toEqual([]);
    const ghosts = [...DYNAMIC_APP_SECTIONS.keys()].filter((s) => !sections.has(s));
    expect(ghosts).toEqual([]);
  });

  test('a department route renders under its own department, never Home', () => {
    // The packet (cc76f755): a department with no surface got a tab
    // that landed on All jobs with Home highlighted. The tab must
    // highlight itself.
    expect(appForRoute({ kind: 'department', code: 'sales' })).toBe('sales');
    expect(appForRoute({ kind: 'department', code: 'operations' })).toBe('operations');
    // Every other route still answers through the catalog.
    // The alarms board is Home's since backlog 92bfcb04 (IT retiring as
    // a department), and the Registry is Engineering's.
    expect(appForRoute({ kind: 'systemYard' })).toBe('home');
    expect(appForRoute({ kind: 'systemYard', at: 'dock' })).toBe('home');
    expect(appForRoute({ kind: 'workflows' })).toBe('engineering');
    expect(appForRoute({ kind: 'watchlist' })).toBe('sales');
    expect(appForRoute({ kind: 'jobDetail', jobId: 'j' })).toBe('home');
    expect(appForRoute({ kind: 'me' })).toBe('home');
  });

  test('an unmatched path renders in the department it was under (design ee3a3a2f Q4)', () => {
    // The /it catch-all returned the yard, so the IT chrome came free,
    // and the not-found that replaced it kept the reader in IT until
    // backlog 92bfcb04 retired the /it prefix (IT retires as a
    // department, design df0ecd8b): a path under it is a path like any.
    expect(appForRoute({ kind: 'notFound', path: '/it/no-such' })).toBe('home');
    expect(appForRoute({ kind: 'notFound', path: '/dashboard/it/no-such' })).toBe('home');
    expect(appForRoute({ kind: 'notFound', path: '/ux/no-such' })).toBe('home');
    expect(appForRoute({ kind: 'notFound', path: '/items' })).toBe('home');
  });

  test('a department this instance does not have is not found, in the Home chrome', () => {
    // Backlog 64656a46 (car 2 of design 8c3e9599), asked for by e543c6fe:
    // a path whose owner is not a live row on this instance is the
    // not-found page with one door Home — never a module-off notice, and
    // never its own department's chrome, for a department the company
    // does not have.
    // Pinned on the Service queue until it went with step 1 of design
    // 01fa5bdf, then on Finance until backlog 92bfcb04 made a station's
    // own pages answer to the tree rather than the registry; the Churn
    // watchlist, Sales's, carries it now.
    const roster = [{ code: 'it', label: 'IT' }, { code: 'finance', label: 'Finance' }];
    const gone = withRoster({ kind: 'watchlist' }, '/watchlist', roster);
    expect(gone).toEqual({ kind: 'notFound', path: '/watchlist', department: 'sales' });
    expect(sectionForRoute(gone)).toBe('me');
    expect(appForRoute(gone)).toBe('home');
    expect(moduleForRoute(gone)).toBeNull();
    // A page a station of the tree owns answers to the tree, not to the
    // registry (backlog 92bfcb04): Engineering and Operations are no
    // department rows, and their pages still render; so does the alarms
    // board, Home's, with no `it` row at all.
    const noDepartments = [{ code: 'sales', label: 'Sales' }];
    expect(withRoster({ kind: 'workflows' }, '/engineering/registry', noDepartments)).toEqual({ kind: 'workflows' });
    expect(withRoster({ kind: 'systemEstate' }, '/operations/estate', noDepartments)).toEqual({ kind: 'systemEstate' });
    expect(withRoster({ kind: 'systemYard' }, '/it', noDepartments)).toEqual({ kind: 'systemYard' });
    const finance: Route = { kind: 'finance', view: { tab: 'overview', entry: '', fact: '' } };
    expect(withRoster(finance, '/finance', noDepartments)).toEqual(finance);
    // A department the roster has, and Home's pages, pass untouched.
    expect(withRoster({ kind: 'watchlist' }, '/watchlist', [{ code: 'sales', label: 'Sales' }])).toEqual({ kind: 'watchlist' });
    expect(withRoster({ kind: 'jobDetail', jobId: 'j' }, '/ux/jobs/j', roster)).toEqual({ kind: 'jobDetail', jobId: 'j' });
    expect(withRoster({ kind: 'department', code: 'it' }, '/it/jobs', roster)).toEqual({
      kind: 'department',
      code: 'it',
    });
  });

  test('a registry that has not answered decides nothing', () => {
    // Loading, or a read that failed: `null`, never an empty roster —
    // an unanswered read taken for "no departments" would turn every
    // department page into not-found (a wrong target answers instead of
    // erroring). The page renders as it always did.
    expect(withRoster({ kind: 'watchlist' }, '/watchlist', null)).toEqual({ kind: 'watchlist' });
    expect(withRoster({ kind: 'department', code: 'x' }, '/x', null)).toEqual({ kind: 'department', code: 'x' });
    // And an already-unmatched path stays what it was.
    expect(withRoster({ kind: 'notFound', path: '/it/nope' }, '/it/nope', [])).toEqual({
      kind: 'notFound',
      path: '/it/nope',
    });
  });

  test('every station selection lights the one alarms-board row, not Operate', () => {
    // Design e765b3fc, car N1 (2026-09-25): the Receiving Yard, the
    // Marshalling Yard and the Crew Board lost their sidebar rows to the
    // one "Department Map" row, so every selection on the map lights
    // that row. Car N3 retired the floor pages and the crew board, so a
    // selection is the only way in. The row is the alarms board's since
    // design 01fa5bdf step 1; a retired path renders in the Home chrome,
    // where its one door leads, since backlog 92bfcb04.
    for (const at of ['gates', 'receiving', 'marshalling', 'dock', 'shop-floor']) {
      expect(sectionForRoute({ kind: 'systemYard', at }), at).toBe('system-yard');
      expect(appForRoute({ kind: 'systemYard', at }), at).toBe('home');
    }
    expect(sectionForRoute({ kind: 'notFound', path: '/it/yard/dock' })).toBe('me');
    expect(sectionForRoute({ kind: 'notFound', path: '/it/crew' })).toBe('me');
  });

  test('the tree floor and every station page light the root\'s tree page, and outlive the IT row', () => {
    // Backlog 92bfcb04 (car 3 of design df0ecd8b): the tree is the
    // company root's page ("the whole tree is the company's view of
    // itself"), not IT's, so it renders in the Home chrome and a roster
    // without `it` — the departments row car 2 retires — leaves it whole.
    const noIt = [{ code: 'sales', label: 'Sales' }];
    for (const route of [
      { kind: 'systemTree' },
      { kind: 'systemStation', station: 'gates' },
      { kind: 'systemStationResources', station: 'gates' },
    ] as const) {
      expect(sectionForRoute(route), route.kind).toBe('system-tree');
      expect(appForRoute(route), route.kind).toBe('home');
      expect(withRoster(route, '/tree', noIt), route.kind).toEqual(route);
    }
  });

  test('no exception names a section no longer produced', () => {
    // An exemption for a dead id reads as "handled" while covering
    // nothing, and quietly widens the hole when an id is renamed onto it.
    const ghosts = [...HOME_CHROME_SECTIONS.keys()].filter((s) => !sections.has(s)).sort();
    expect(ghosts).toEqual([]);
  });

  test('an exception really does land in the Home app', () => {
    // The exceptions are documented as "renders under Home chrome". If
    // one ever gains a catalog entry, it stops being an exception and
    // its row above should go — this catches the half-move.
    for (const s of HOME_CHROME_SECTIONS.keys()) {
      expect(appForSection(s), `${s} has a catalog entry now — drop its exception`).toBe('home');
    }
  });
});

describe('the module gate a route answers to', () => {
  test('only declared module absence hides Vendors, preserving financial details', () => {
    const off = { kind: 'ready' as const, modules: { warehouse: false }, labels: {} };
    const on = { ...off, modules: { warehouse: true } };
    const vendors: Route = { kind: 'vendors' };
    expect(withManifest(vendors, '/finance/vendors', off)).toEqual({ kind: 'notFound', path: '/finance/vendors' });
    expect(withManifest({ kind: 'vendor', vendorLookup: 'v' }, '/finance/vendors/v', off)).toEqual({ kind: 'notFound', path: '/finance/vendors/v' });
    expect(withManifest(vendors, '/finance/vendors', on)).toEqual(vendors);
    for (const route of [{ kind: 'po', poId: 'p' }, { kind: 'vendorInvoice', vendorInvoiceId: 'b' }] as const) {
      expect(appForRoute(route)).toBe('finance');
      expect(moduleForRoute(route)).toBeNull();
      expect(withManifest(route, '/financial-detail', off)).toEqual(route);
    }
    expect(withManifest({ kind: 'watchlist' }, '/watchlist', off)).toEqual({ kind: 'watchlist' });
  });

  test('manifest loading and failure never normalize a known route to absent', () => {
    for (const manifest of [{ kind: 'loading' }, { kind: 'error' }] as const) {
      expect(withManifest({ kind: 'vendors' }, '/finance/vendors', manifest)).toEqual({ kind: 'vendors' });
    }
    const absent: Route = { kind: 'notFound', path: '/missing' };
    expect(withManifest(absent, '/missing', { kind: 'ready', modules: {}, labels: {} })).toEqual(absent);
  });

  // Backlog f9b43965: App.svelte carried a hand-written
  // `routeRequiredModule` switch beside the catalog's own `module`
  // field — one surface, two module ids. It named /ux/support's module
  // 'shipping', so a direct visit to the support page answered
  // "Shipments is not enabled" for a page with nothing to do with
  // shipments, while the nav row was hidden on 'support'. Same
  // CLAUDE.md §9a class as MODEL_ROUTES / MODEL_KINDS, and the same
  // fix: one answer derived from the catalog, not a second list. (The
  // support page itself went with step 1 of design 01fa5bdf; Finance
  // carries the pin.)

  test('a gated page answers to its own row’s module', () => {
    const finance: Route = { kind: 'finance', view: { tab: 'overview', entry: '', fact: '' } };
    expect(moduleForRoute(finance)).toEqual({ id: 'finance', label: 'Finance' });
    expect(moduleForRoute({ kind: 'newInvoice' })).toEqual({ id: 'finance', label: 'Finance' });
  });

  test('My schedule answers to its own row, not the Release calendar', () => {
    // Backlog eff0c5e5 (page audit 0e4fef17, gap 1; David approved
    // 2026-09-24): /ux/calendar/me WAS the `schedule` row's path (it is
    // /me/calendar since backlog 5cb56bb3), but
    // its kind lit the `calendar` row — so it highlighted Release
    // calendar under Production and was gated on the calendar module,
    // which the live instance has off, and every visit answered
    // ModuleDisabled for a page whose own row is always-on in Home.
    expect(ROUTE_CATALOG.schedule.path).toBe('/me/calendar');
    expect(sectionForRoute({ kind: 'myCalendar' })).toBe('schedule');
    expect(appForRoute({ kind: 'myCalendar' })).toBe('home');
    expect(moduleForRoute({ kind: 'myCalendar' })).toBeNull();
  });

  test('only /me/calendar lights My schedule', () => {
    // Backlog 3b50fe11 (2026-09-24): the service week grid lit this row
    // too, until it was moved to the Service queue's; both went with
    // step 1 of design 01fa5bdf. One page per My schedule row.
    const lightingMySchedule = ROUTE_KINDS.filter((kind) => sectionForRoute({ kind } as Route) === 'schedule');
    expect(lightingMySchedule).toEqual(['myCalendar']);
  });

  test('a route requires exactly the module that hides its own nav row', () => {
    // The drift this refuses: the module that HIDES a sidebar row and
    // the module that gates the ROUTE behind it are one fact.
    for (const kind of ROUTE_KINDS) {
      const entry = (ROUTE_CATALOG as Record<string, { module?: string } | undefined>)[
        sectionForRoute({ kind } as Route)
      ];
      expect(moduleForRoute({ kind } as Route)?.id ?? null, kind).toEqual(entry?.module ?? null);
    }
  });

  test('a surface with no module in the catalog is never gated', () => {
    // Entries without a `module` field are always-on — the catalog
    // says so, and this is the only place that decides it.
    expect(moduleForRoute({ kind: 'jobDetail', jobId: 'j' })).toBeNull();
    expect(moduleForRoute({ kind: 'watchlist' })).toBeNull();
    expect(moduleForRoute({ kind: 'me' })).toBeNull();
    // A department jobs view is one surface for every declared
    // department: no catalog row, so nothing to gate it on.
    expect(moduleForRoute({ kind: 'department', code: 'sales' })).toBeNull();
  });
});
