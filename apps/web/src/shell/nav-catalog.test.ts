// The nav catalog is the single source of truth for which app owns a
// surface. These tests hold two lines.
//
// First, the de-duplication that made the app split safe: app
// membership used to live in two sets, in two vocabularies, in two
// files (AppShell's `MODEL_ROUTES: Set<RouteName>` for the sidebar,
// App.svelte's `MODEL_KINDS: Set<Route['kind']>` for the active tab),
// which had to agree for every routed surface or a page rendered under
// the wrong tab with nothing failing. That membership set is still
// pinned verbatim against the deleted list — it now belongs to the IT
// app rather than a top-level System Model tab, but which surfaces
// travel together has not changed.
//
// Second, the split itself: every surface belongs to exactly one app,
// every app the tab bar advertises can actually be reached, and no
// surface is stranded in an app with no tab.

import { describe, it, expect } from 'bun:test';
import type { Department } from '@boss/web-kit/nav';
import {
  APP_SUBJECT_KINDS,
  ROUTE_CATALOG,
  STATION,
  appForSection,
  departmentJobsPath,
  departmentLanding,
  unhostedPages,
  type NavItem,
} from './nav-catalog';
import { withRoster } from './sections';
import { STATION_OWNERS } from '../../scripts/open-page-audits';
import { sidebarOf } from './station-trail';
import { parseRoute } from '../router';
import { pagePath } from './page-address';
import { ADDRESSES, pageAt } from '../../tests/fixtures/station-tree';
import { readdirSync, readFileSync } from 'node:fs';

/// The departments registry's rows, read from the files that seed them
/// rather than restated here — restating is the drift this test exists
/// to catch.
///
/// They come from TWO places, which is itself worth knowing: the
/// migration seeds thirteen on every instance
/// (`20260919181324-a-department-is-a-subject.sql`, `it` among them —
/// the platform's), and the playground tenant declares its roster
/// (`examples/brewery/seeds/departments.toml`). The SPA reads them from
/// `GET /api/departments` at boot, so these tests hand the seeded set
/// to the checks below the way the shell reads the fetched one. They were
/// read from the `(employee, department)` Classes until backlog
/// c87e3d6d retired those (2026-09-27).
function registryDepartments(): ReadonlyArray<string> {
  const core = readFileSync(
    new URL(
      '../../../../infra/postgres/schema/20260919181324-a-department-is-a-subject.sql',
      import.meta.url,
    ),
    'utf8',
  );
  const coreCodes = [
    ...core.matchAll(
      /\(\s*'([a-z-]+)',\s*'[^']*',\s*'(?:operations|revenue|support|governance)',\s*\d+\s*\)/g,
    ),
  ].map((m) => m[1]!);

  const tenant = readFileSync(
    new URL('../../../../examples/brewery/seeds/departments.toml', import.meta.url),
    'utf8',
  );
  const tenantCodes = [...tenant.matchAll(/^code = "([a-z-]+)"$/gm)].map((m) => m[1]!);

  const all = [...new Set([...coreCodes, ...tenantCodes])];
  // A parser that silently matched nothing would make every
  // assertion below vacuous.
  expect(coreCodes.length).toBeGreaterThan(10);
  expect(tenantCodes.length).toBeGreaterThan(0);
  return all;
}

const SEEDED: ReadonlyArray<Department> = registryDepartments().map((code) => ({
  code,
  label: code,
}));
/// Verbatim copy of AppShell.svelte's deleted `MODEL_ROUTES`. These
/// surfaces moved wholesale from the retired `model` app into `it` —
/// the review resolved that IT is the department and System Model lives
/// inside it — and, when IT retired as a department (backlog 92bfcb04),
/// to the tier-1 stations that host them. The MEMBERSHIP
/// is still pinned verbatim: the app they belong to changed, which
/// surfaces belong together did not. If a future change moves a
/// surface into or out of the set, this list is the thing to update,
/// deliberately. 'system-experiments' and 'policy' left with their
/// pages in step 1 of design 01fa5bdf (2026-11-17).
const LEGACY_MODEL_ROUTES: ReadonlyArray<string> = [
  'system-monitoring', 'system-step-plugins', 'system-dispatcher',
  'system-subjects', 'system-dispatcher-rules', 'system-dispatcher-rule',
  'system-kb', 'system-design',
  // One entry, not two. `workflows` (the authoring row, already
  // dropped from the sidebar) and `workflows` (the catalog) were
  // separate keys pointing at the same path; the rename collapsed
  // them, which is what surfaced the redundancy.
  'workflows', 'auth-admin',
];

const entries = Object.entries(ROUTE_CATALOG) as ReadonlyArray<[string, NavItem]>;

/// The station rows the platform seed publishes (infra/platform/stations/),
/// read the way the seed reads them, so the ids and names the catalog
/// spells are held to the rows (CLAUDE.md §9a). Car 1 of design deba3000
/// (backlog 03fb75c8) read them for the hosts; the owner pins read them
/// too since backlog 92bfcb04, because a page IT owned is owned by the
/// tier-1 station it is hosted at or beneath.
type StationRow = Readonly<{ id: string; name: string; status: string; parent?: string }>;
const STATIONS_DIR = new URL('../../../../infra/platform/stations/', import.meta.url);
const STATION_ROWS: ReadonlyArray<StationRow> = readdirSync(STATIONS_DIR)
  .filter((f) => f.endsWith('.toml'))
  .flatMap((f) => {
    const parsed = Bun.TOML.parse(readFileSync(new URL(f, STATIONS_DIR), 'utf8')) as {
      station?: ReadonlyArray<StationRow>;
    };
    return parsed.station ?? [];
  });
const byId = new Map(STATION_ROWS.map((r) => [r.id, r]));
/// The root: the one row naming no parent.
const ROOT = STATION_ROWS.find((r) => r.parent === undefined)!;
/// The station and every station above it, nearest first.
function lineage(id: string): ReadonlyArray<StationRow> {
  const row = byId.get(id);
  return row === undefined ? [] : [row, ...(row.parent ? lineage(row.parent) : [])];
}
/// A department is a tier-1 station: a direct child of the root
/// (docs/design/factory-taxonomy-v2.md). Their names are owners too.
const TIER_ONE: ReadonlySet<string> = new Set(
  STATION_ROWS.filter((r) => r.parent === ROOT.id && r.status === 'active').map((r) => r.name),
);
/// The owner a page hosted at `host` takes: the tier-1 station at or
/// above it, or Home for a page the root itself hosts.
function tierOneOwner(host: string): string {
  const above = lineage(host);
  return above.find((s) => TIER_ONE.has(s.name))?.name ?? 'home';
}

describe('nav catalog — app assignment', () => {
  it('every catalog entry declares an owner', () => {
    const missing = entries.filter(([, v]) => v.owner === undefined).map(([k]) => k);
    expect(
      missing,
      `these surfaces declare no owner and would render under whichever tab ` +
        `they happened to fall back to: ${missing.join(', ')}`,
    ).toEqual([]);
  });

  it('ONE owner field: the app and department fields it replaced are gone', () => {
    // Car 2 of design 8c3e9599 (backlog 64656a46). Which department owns
    // a surface was written as `app` (its tab) and as `department` (what
    // it lists), and the two disagreed on the Service queue — app
    // `service`, department `support`. One field cannot disagree with
    // itself (CLAUDE.md §9a).
    const stale = entries
      .filter(([, v]) => 'app' in v || 'department' in v)
      .map(([k]) => k);
    expect(stale).toEqual([]);
  });

  /// The surfaces IT owned when it retired as a department: the System
  /// Model set above plus what IT gained after the app split. Each one
  /// is owned since backlog 92bfcb04 (car 3 of design df0ecd8b) by the
  /// tier-1 station it is hosted at or beneath, with no host moved — so
  /// a surface still cannot silently change owner: its owner is derived
  /// from where it is hosted, and this list is what IT handed over.
  const FORMERLY_IT: ReadonlyArray<string> = [
    ...LEGACY_MODEL_ROUTES,
    'system-yard', 'system-performance', 'system-estate', 'system-codebase',
    'system-registry-drift', 'system-agents', 'system-credentials',
  ];

  it('IT owns no surface: each page it owned is owned by the tier-1 station above its host', () => {
    // The finish line of backlog 92bfcb04: no catalog row is owned by
    // `it` (17 were at e1cf1b465, 2026-11-21).
    expect(entries.filter(([, v]) => (v.owner as string) === 'it').map(([k]) => k)).toEqual([]);
    for (const key of FORMERLY_IT) {
      const e = (ROUTE_CATALOG as Readonly<Record<string, NavItem | undefined>>)[key];
      expect({ key, hosted: e?.host !== undefined }).toEqual({ key, hosted: true });
      expect({ key, owner: e!.owner }).toEqual({ key, owner: tierOneOwner(e!.host!) });
    }
    // The three owners that answer: the root's page is Home's, the rest
    // are Engineering's or Operations'.
    expect([...new Set(FORMERLY_IT.map((k) => ROUTE_CATALOG[k as keyof typeof ROUTE_CATALOG].owner))].sort()).toEqual([
      'engineering', 'home', 'operations',
    ]);
  });

  // The IT tab strip drew the Registry family and the Operate pair as
  // tabs over one row each (the 2026-08-31 consolidation, 1f6d55e0).
  // Since backlog 92bfcb04 a station's sidebar is the strip: every page
  // it hosts is a row there (backlog 474e2c1c), so each tab is a row of
  // its host station's sidebar, and only the doors reached from a page
  // stay unlisted.
  it('the tabs IT drew are rows of their host station sidebar; only the documented doors stay unlisted', () => {
    const FORMER_TABS: ReadonlyArray<string> = [
      'system-performance', 'system-dispatcher', 'system-dispatcher-rules', 'system-step-plugins',
      'system-subjects', 'system-registry-drift', 'system-agents', 'system-credentials',
    ];
    for (const key of FORMER_TABS) {
      const e = ROUTE_CATALOG[key as keyof typeof ROUTE_CATALOG];
      const s = sidebarOf({ kind: 'station', id: e.host! }, ADDRESSES);
      const ids = s.kind === 'ready' ? s.items.map((i) => i.id) : [];
      expect({ key, unlisted: e.unlisted === true, inSidebar: ids.includes(key) }).toEqual({
        key, unlisted: false, inSidebar: true,
      });
    }
    // Doors reached from a parent page rather than a sidebar row: the
    // rule editor from the rules list, Auth admin by design (1f6d55e0).
    for (const key of ['system-dispatcher-rule', 'auth-admin'] as const) {
      expect({ key, unlisted: ROUTE_CATALOG[key].unlisted }).toEqual({ key, unlisted: true });
    }
  });

  it('a landing is the entry naming its code: /it the alarms board, /finance Finance, and a station its own page', () => {
    // Design 8c3e9599 §5. The alarms board is Home's since backlog
    // 92bfcb04 and still answers /it, which car 2 of design df0ecd8b
    // keeps; Finance's page answers /finance without the tree.
    expect(departmentLanding('it')?.id).toBe('system-yard');
    expect(departmentLanding('finance')?.id).toBe('finance');
    expect(ROUTE_CATALOG['system-yard'].label).toBe('Alarms');
    expect(pageAt('system-yard')).toBe('/alarms');
    expect(parseRoute('/it')).toEqual({ kind: 'systemYard' });
    expect(parseRoute('/alarms', '', ADDRESSES)).toEqual({ kind: 'systemYard' });
    // No code takes a first-owned-entry fallback: Engineering and
    // Operations own pages now, and a fallback would render the Registry
    // at /engineering and the audit log at /operations in place of the
    // stations' own pages.
    for (const code of ['engineering', 'operations', 'home', 'sales']) {
      expect({ code, landing: departmentLanding(code)?.id }).toEqual({ code, landing: undefined });
    }
    expect(parseRoute('/engineering', '', ADDRESSES)).toEqual({ kind: 'department', code: 'engineering' });
    expect(parseRoute('/operations', '', ADDRESSES)).toEqual({ kind: 'department', code: 'operations' });
    // One entry per code, or the field answers nothing.
    const named = entries.map(([, v]) => v.landing).filter((c): c is string => c !== undefined);
    expect(named.length).toBe(new Set(named).size);
    // The four rows the map replaced are gone from the catalog too — no
    // row is left pointing at a floor page (no shims before 1.0.0).
    const catalog = ROUTE_CATALOG as Readonly<Record<string, NavItem | undefined>>;
    for (const gone of [
      'system-receiving', 'system-marshalling', 'system-crew',
      // design 01fa5bdf step 1
      'system-incidents', 'system-atlas', 'system-fleet', 'system-experiments', 'policy',
    ]) {
      expect(catalog[gone], gone).toBeUndefined();
    }
  });

  it('the /ux business pages and HR are gone from the catalog (design 01fa5bdf step 1)', () => {
    const catalog = ROUTE_CATALOG as Readonly<Record<string, NavItem | undefined>>;
    for (const gone of [
      'sales', 'service', 'qa', 'warehouse', 'shipping', 'support', 'exec', 'catalog', 'parts',
      'products', 'people', 'assets', 'shop', 'marketing-assets', 'hr', 'watchlist',
    ]) {
      expect({ gone, entry: catalog[gone] }).toEqual({ gone, entry: undefined });
    }
    // And no entry left points under a removed /ux address.
    const removed = /^\/ux\/(accounts|assets|catalog|exec|marketing-assets|parts|people|products|qa|sales|service|shipping|shipments|shop|support|warehouse)(\/|$)|^\/people\/hr$/;
    expect(entries.filter(([, v]) => removed.test(pagePath(v, ADDRESSES) ?? '')).map(([k]) => k)).toEqual([]);
    // The watchlist kept its gate: the `accounts` entry is it now, at
    // the root since backlog 5cb56bb3, where its address is its slug.
    expect(pagePath(ROUTE_CATALOG.accounts, ADDRESSES)).toBe('/watchlist');
    expect(ROUTE_CATALOG.accounts.permKey).toBe('accounts');
  });

  // A STATION'S SIDEBAR IS WHAT IT HOSTS (backlog 474e2c1c, David
  // 2026-11-19). The department rows (`departmentRows`, a department's
  // owned entries then a Jobs row) and the hand-kept Home group retired:
  // they drew departments the company no longer has. The shell keeps no
  // list of its own — it renders `sidebarOf`, so this reads the rows the
  // sidebar renders rather than scraping a component.
  it('the shell keeps no list of its own: no department rows, no hand-kept group', () => {
    const shell = readFileSync(new URL('./AppShell.svelte', import.meta.url), 'utf8');
    for (const gone of ['const APP_SURFACES', 'const IT_GROUPS', 'const HOME_GROUPS', 'departmentRows', 'inPerspective']) {
      expect({ gone, found: shell.includes(gone) }).toEqual({ gone, found: false });
    }
    expect(shell).toContain('sidebarOf(');
    const catalog = readFileSync(new URL('./nav-catalog.ts', import.meta.url), 'utf8');
    for (const gone of ['function departmentRows', 'function appsFor', 'function inPerspective', 'department-jobs']) {
      expect({ gone, found: catalog.includes(gone) }).toEqual({ gone, found: false });
    }
  });

  it('every listed surface has a sidebar entrance: at its host station, or at Home', () => {
    const missing = entries
      .filter(([, v]) => v.unlisted !== true)
      .filter(([k, v]) => {
        const s = sidebarOf(v.person === true ? { kind: 'home' } : { kind: 'station', id: v.host! }, ADDRESSES);
        return s.kind !== 'ready' || !s.items.some((i) => i.id === k);
      })
      .map(([k]) => k);
    expect(missing, `listed catalog surfaces without a sidebar entrance: ${missing.join(', ')}`).toEqual([]);
  });

  it('no surface is left in the retired catch-all "user" app', () => {
    // `/ux` was one tab holding 24 surfaces. The split exists to end
    // that; a straggler here means a surface nobody re-homed.
    const stragglers = entries
      .filter(([, v]) => (v.owner as string) === 'user')
      .map(([k]) => k);
    expect(stragglers).toEqual([]);
  });

  it('no surface is left in the retired "model" app', () => {
    // System Model stopped being a top-level app when the review made
    // IT the department that owns it. A straggler here would render
    // under a tab that no longer exists.
    const stragglers = entries
      .filter(([, v]) => (v.owner as string) === 'model')
      .map(([k]) => k);
    expect(stragglers).toEqual([]);
  });
});

describe('appForSection — the App.svelte tab derivation', () => {
  it('resolves surfaces to their app', () => {
    expect(appForSection('system-yard')).toBe('home');
    expect(appForSection('accounts')).toBe('sales');
    expect(appForSection('finance')).toBe('finance');
    // 'All jobs' sat on Home deliberately until the list went with step
    // 1 of design 01fa5bdf; a packet's own page takes Home's fallback
    // section for the same reason (feedback 4b454768: "I shouldn't be
    // jerked around through apps as I work").
    expect(appForSection('vendors')).toBe('finance');
    expect(appForSection('system-monitoring')).toBe('operations');
    expect(appForSection('workflows')).toBe('engineering');
    expect(appForSection('inbox')).toBe('home');
  });

  it('falls back to Home for unknown sections', () => {
    // `me` is App.svelte's terminal fallback in the activeSection
    // ternary and has no catalog entry. Home is where personal
    // surfaces live, so that is the right landing for the fallback.
    expect(appForSection('me')).toBe('home');
    expect(appForSection('definitely-not-a-section')).toBe('home');
  });
});

describe('departments map to apps', () => {
  it('every catalog owner names a seeded department or a tier-1 station', () => {
    // The other half of "apps are departments": a catalog entry owned by
    // a department the registry does not declare would render under no
    // tab at all. A department is a tier-1 station, so since backlog
    // 92bfcb04 (IT retiring) a tier-1 station's name is an owner too —
    // read from the station rows, never typed here.
    const codes = new Set(SEEDED.map((d) => d.code));
    expect(TIER_ONE.has('engineering') && TIER_ONE.has('operations')).toBe(true);
    const invented = entries
      .map(([, v]) => v.owner)
      .filter((a): a is string => a !== undefined && a !== 'home' && a !== 'simulator')
      .filter((a) => !codes.has(a) && !TIER_ONE.has(a));
    // The owners that are stations and no department row are the set the
    // page-audit march audits under `it` (scripts/open-page-audits.ts):
    // one fact in two places, so it is held equal here (CLAUDE.md §9a).
    const stationOnly = new Set(
      entries
        .map(([, v]) => v.owner)
        .filter((a): a is string => a !== undefined && a !== 'home' && a !== 'simulator' && !codes.has(a)),
    );
    expect([...stationOnly].sort()).toEqual([...STATION_OWNERS].sort());
    expect(
      [...new Set(invented)],
      `these catalog owners name no department in 01-registries.sql or the playground seed: ${invented.join(', ')}`,
    ).toEqual([]);
  });
  it('the department jobs path round-trips through the router, code included', () => {
    // The path is the one spelling both halves share: the sidebar row
    // builds it here, the router parses it. A code with a character the
    // URL would eat must survive the trip.
    for (const code of ['sales', 'operations', 'front of house', 'it']) {
      expect(parseRoute(departmentJobsPath(code))).toEqual({ kind: 'department', code });
    }
    expect(departmentJobsPath('sales')).toBe('/sales/jobs');
  });
});

describe('every concrete Subject kind is claimed by an app', () => {
  /// The subject-kind registry is a taxonomy, not a flat list: rows
  /// carry a `parent_kind`, and the roots with children (`person`,
  /// `object`, `intangible`) are abstract — `account` specializes
  /// `person`, and nothing is ever of kind `person` itself. So this
  /// exempts roots-with-children structurally rather than naming them,
  /// which means a future abstract root is exempt automatically and a
  /// future concrete kind is not.
  ///
  /// Rows look like:
  ///   ('account', 'Account', 'desc…', 'platform', 10, 'person'),
  /// with the kind first and parent_kind last. Descriptions contain
  /// commas and parentheses, so this anchors on those two positions
  /// rather than splitting fields.
  function taxonomy(): ReadonlyArray<{ kind: string; parent: string | null }> {
    const sql = readFileSync(
      new URL('../../../../infra/postgres/schema/01-registries.sql', import.meta.url),
      'utf8',
    );
    // Walk lines from the INSERT to the statement terminator. Slicing
    // on the first `;` truncated the block at a semicolon INSIDE a
    // description ("one row per tenant; the subject…"), which silently
    // yielded only the six root rows.
    const lines = sql.slice(sql.indexOf('INSERT INTO subject_kinds')).split('\n');
    const rows: Array<{ kind: string; parent: string | null }> = [];
    for (const line of lines) {
      const isLast = line.trimEnd().endsWith(';');
      // Kind is the first quoted token; parent_kind is the last field.
      // Parsed positionally rather than by one big regex — the
      // descriptions carry commas, parens, quotes and em-dashes, and a
      // regex threading past all of them matched only the rows ending
      // in NULL.
      const kind = /^\s*\('([a-z_-]+)'/.exec(line)?.[1];
      if (!kind) {
        if (isLast) break;
        continue;
      }
      // Strip the row's closing `),` FIRST — otherwise the last comma
      // in the line is the trailing one and the field comes back empty.
      const inner = line.trim().replace(/\),?$/, '');
      const last = inner.slice(inner.lastIndexOf(',') + 1).trim();
      const parent = last.startsWith('NULL')
        ? null
        : (/^'([a-z_-]+)'/.exec(last)?.[1] ?? null);
      rows.push({ kind, parent });
      // Terminator checked AFTER parsing: the final row ends `NULL);`,
      // so breaking first silently dropped it — and it was `custom`,
      // one of the two kinds this whole test exists to catch.
      if (isLast) break;
    }
    // A parser that silently matched nothing — or only some rows —
    // would make every assertion below vacuous. It did exactly that
    // once.
    expect(rows.length).toBeGreaterThan(15);
    expect(rows.filter((r) => r.parent !== null).length).toBeGreaterThan(5);
    return rows;
  }

  it('claims every kind that is not an abstract root', () => {
    const rows = taxonomy();
    const hasChildren = new Set(rows.map((r) => r.parent).filter(Boolean) as string[]);
    const claimed = new Set(Object.values(APP_SUBJECT_KINDS).flat());

    const unclaimed = rows
      .filter((r) => !(r.parent === null && hasChildren.has(r.kind)))
      .map((r) => r.kind)
      .filter((k) => !claimed.has(k));

    expect(
      unclaimed,
      `concrete Subject kinds no app claims, so search never floats them: ` +
        unclaimed.join(', '),
    ).toEqual([]);
  });

  it('claims nothing the registry does not define', () => {
    const known = new Set(taxonomy().map((r) => r.kind));
    const stale = [...new Set(Object.values(APP_SUBJECT_KINDS).flat())].filter(
      (k): k is string => k !== undefined && !known.has(k),
    );
    expect(stale, `claimed but not a registered kind: ${stale.join(', ')}`).toEqual([]);
  });

  it('leaves the abstract roots unclaimed', () => {
    // The other direction: claiming `person` would rank a kind that
    // has no instances, which is noise in every result set.
    const claimed = new Set(Object.values(APP_SUBJECT_KINDS).flat());
    for (const root of ['person', 'object', 'intangible']) {
      expect(claimed.has(root), `${root} is abstract and should not be claimed`).toBe(
        false,
      );
    }
  });
});

describe('a surface that lists a department names it by its owner', () => {
  // Backlog 423a531d (2026-09-22). The Service queue and the Sales
  // pipeline were mounted with a hardcoded workflow kind —
  // `field-service` and `sale`, both authored only in a tenant's seed
  // bundle and published by no instance running another tenant — so
  // both rendered a title and a permanent "No jobs match", with
  // nothing holding the literal to anything. What a surface FILTERS on
  // is a DEPARTMENT, because a department's work is several protocols
  // (Sales runs receive-a-sponsorship AND receive-an-inquiry), so no
  // single kind could have expressed it even once corrected.
  //
  // Since car 2 of design 8c3e9599 that department is the entry's
  // OWNER, the one field that also places it under a tab. It was a
  // second `department` field until then, and on the Service queue the
  // two disagreed: tab `service`, filter `support`. The queue lists the
  // Service department's packets now, under the Service tab.
  const SEEDED_CODES = new Set(registryDepartments());

  it('every department owner is one the Class registry seeds, or a tier-1 station', () => {
    for (const [key, e] of entries) {
      if (e.owner === 'home') continue;
      expect([key, SEEDED_CODES.has(e.owner!) || TIER_ONE.has(e.owner!)]).toEqual([key, true]);
    }
  });

  // The two jobs-queue surfaces (Service queue, Sales pipeline) and the
  // parts surface (backlog 044dffa1) were pinned here until they went
  // with step 1 of design 01fa5bdf.

  // Backlog 4d4dc204 (2026-09-23, page audit 3f964c57 gap 2): /ux/finance
  // made no jobs read and linked nowhere that did, so a receive-a-payout
  // packet waiting at its post step for 2.6 days was on no finance
  // surface. Same field, same reason as the warehouse's above.
  it('the finance surface lists the finance department it sits under', () => {
    expect(ROUTE_CATALOG.finance.owner).toBe('finance');
  });
});

describe('standalone Views retirement', () => {
  it('removes Views without removing the remaining Home catalog entries', () => {
    for (const path of ['/ux/views', '/views']) {
      expect(withRoster(parseRoute(path, '', ADDRESSES), path, SEEDED, ADDRESSES).kind).toBe('notFound');
    }
    const rows = Object.values(ROUTE_CATALOG);
    expect(rows.some((row) => row.path === '/ux/views' || row.label === 'Views')).toBe(false);
    // 'jobs' (All jobs) went with step 1 of design 01fa5bdf.
    for (const id of ['inbox', 'schedule']) {
      expect(rows.some((row) => row.id === id)).toBe(true);
    }
  });
});

describe('every page names the station that hosts it', () => {
  // Car 1 of design deba3000 (backlog 03fb75c8, David 2026-11-10): a
  // page has one host station, declared beside its registration here,
  // by the station's ID — the one field of a station row that never
  // changes (its name, and with it its address, can). These tests read
  // the rows from infra/platform/stations/, the files the platform seed
  // publishes, so the ids the catalog spells are held to the rows they
  // name (CLAUDE.md §9a) rather than restated.
  // The rows are read once, at module scope (STATION_ROWS below), since
  // the owner pins read them too (backlog 92bfcb04).
  const rows = STATION_ROWS;
  // A reader that silently matched nothing would make every assertion
  // below vacuous.
  expect(rows.length).toBeGreaterThan(10);
  // The root: the one row naming no parent (validate_station_tree
  // refuses a tree with any other number of roots).
  expect(rows.filter((r) => r.parent === undefined).length).toBe(1);

  it('every station the catalog names is an active row, under the name it is given here', () => {
    for (const [name, id] of Object.entries(STATION)) {
      const row = byId.get(id);
      expect([name, row?.name, row?.status]).toEqual([name, name, 'active']);
    }
  });

  it('every host is one of those stations, spelled by id', () => {
    const named = new Set<string>(Object.values(STATION));
    for (const [key, e] of entries) {
      if (e.host === undefined) continue;
      expect([key, named.has(e.host)]).toEqual([key, true]);
    }
  });

  // Design deba3000 §1: company-level pages sit at the root. Since step
  // 1 of design 01fa5bdf the /it landing is only the alarms board (and
  // the train yard's release and cancel board under `at`): every
  // station's alarms, which is the company's view, not one station's.
  it('the company-level pages are hosted at the root', () => {
    expect<string | undefined>(ROUTE_CATALOG['system-yard'].host).toBe(ROOT.id);
  });

  // Design 01fa5bdf (David 2026-11-17): Executive dissolves — its
  // personal parts go to /me, the rest to the root (878fd1e7). A page
  // hosted there would be one more thing that retirement has to move.
  it('no page is hosted at Executive or beneath it', () => {
    for (const [key, e] of entries) {
      if (e.host === undefined) continue;
      expect([key, lineage(e.host).some((s) => s.name === 'executive')]).toEqual([key, false]);
    }
  });

  // The host is placement; the owner is the tab and the packets the
  // page lists (design 8c3e9599). Where the owner is itself a station of
  // the tree (Finance), the host must not take the page somewhere else.
  it('a page whose owner is a station is hosted at that station or beneath it', () => {
    const stationNames = new Set(rows.map((r) => r.name));
    for (const [key, e] of entries) {
      if (e.owner === undefined || !stationNames.has(e.owner)) continue;
      const above = e.host === undefined ? [] : lineage(e.host).map((s) => s.name);
      expect([key, above.includes(e.owner)]).toEqual([key, true]);
    }
  });

  // The report (design deba3000 §Shape): the pages with no host yet.
  // It fails nothing — the migration is incremental, a few pages a car —
  // and prints `unhosted-pages:<n>`, a number that falls, the way
  // infra/lint/rows-still-in-v1-words.sh prints `v1-rows:<n>`. When it
  // reaches zero, car 3 of the design makes `host` required and this
  // becomes a pin.
  // A person's page (`person`, at /me) is hosted at the signed-in
  // person's own station, whose page the session decides rather than
  // the tree (backlog 5cb56bb3), so it is not on the report.
  it('the unhosted report lists exactly the catalog entries with no host', () => {
    const report = unhostedPages();
    expect(report.map((e) => e.id)).toEqual(
      Object.values(ROUTE_CATALOG)
        .filter((e) => e.host === undefined && e.person !== true)
        .map((e) => e.id),
    );
    console.info(`unhosted-pages:${report.length} ${report.map((e) => e.id).join(' ')}`);
  });
});
