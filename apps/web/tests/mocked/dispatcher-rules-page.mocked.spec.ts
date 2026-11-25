import { isPageWrite } from './_smokeMocks';
// /engineering/registry/rules — every control the page audit counted, pinned
// (page-audit 08a444bc, step `test`).
//
// The audit's inventory (controls_md, measured 2026-09-23 against
// c43c7d03): 4 kinds of link — the breadcrumb, "+ New rule" in the
// header, "+ New rule" inline in the empty state, and one rule-name
// link per row — 0 buttons, 0 forms, 1 read (`GET
// /api/dispatcher/rules`), 0 writes. Since then #586 turned "+ New
// rule" into a link to authoring guidance rather than a create form
// (backlog 7d9df2fe, design ff1c3615), and added one line of prose
// beside it; dispatcher-rule-new.mocked.spec.ts pins what that guidance
// says, and this spec pins the list page as it stands on origin/main
// after that change. Before this spec the route was reached only by the
// three crawls, and nothing asserted what a row says, how rows are
// ordered, what the header claims when the read fails, or where the
// links land.
//
// THIS SPEC PINS THE PAGE AS IT IS, INCLUDING FILED DEFECTS, and names
// the item at each one, so the car that fixes a gap flips the assertion
// named for it:
//   gap 1 (14371116) the header counted a failed read as "0 active
//                    rules" — FIXED: it says the count is unknown;
//   gap 2 (cae1a377) the failure line carried no FAILURE_MARKER — FIXED:
//                    it carries it and role=alert, and outage-crawl no
//                    longer holds the route in SILENT;
//   gap 4 (f9e34a2c) why/source/authored/when and authored_registry were
//                    received and not rendered — FIXED: each row folds its
//                    why under its name, its when under its trigger, names
//                    its handler where a do count stood, and says who
//                    declared it, a live-only product rule marked as the
//                    drift it is; an unreadable authored registry says so
//                    above the table and turns every file verdict unknown;
//   gap 5 (43c4451a) no row said when its rule last fired or whether it
//                    was dead-lettering, so a stalled rule and an idle one
//                    painted the same — FIXED: a second read,
//                    /api/yard/rule-firings, fills a Last fired and a
//                    Dead-letters column, and a dead-letter newer than
//                    the newest firing says "failing";
//   gap 6 (0a98d93f) no registry tab bar — FIXED: the page renders under
//                    the registry tabs, with a Rules tab of its own;
//   gap 7 (3071e235) the editor the row links and "+ New rule" land on
//                    had no ROUTE_CATALOG path of its own — FIXED: it is
//                    catalogued as /engineering/registry/rules/:ruleName, the
//                    pattern surface-opens records it under.
// Gap 8 (a9c4ad40) asked for both throw branches of the page's one read
// to be pinned; the two failure tests at the bottom pin both, as the
// page renders them, and ruleAuthoring.test.ts pins them at the read.
//
// The fixture is three rules read from infra/dispatcher/rules/ (their
// names, triggers and handlers as the files spell them), a tenant rule,
// and one row with no trigger — the third branch of describeTrigger,
// which no live row reaches — that is also the live-only product rule
// (authored:false, source product). Versions, whys and the tenant row
// are invented. Every live row has exactly one `do` step (65 of 65,
// measured); the tenant row is given two handlers, so the cell is seen
// to list them.

import { expect, test, type Page, type Request, type Route } from './_test';
import { mountPage, settledReads } from './_helpers';
import { installSmokeMocks, signInWithPolicy } from './_smokeMocks';
import { FAILURE_MARKER } from './_routes';
import { parseRoute as parseRouteAt } from '../../src/router';
import { ADDRESSES } from '../fixtures/station-tree';
import { pagePath } from '../../src/shell/page-address';
import type { NavItem } from '../../src/shell/nav-catalog';
import { ROUTE_CATALOG } from '../../src/shell/nav-catalog';
import { sectionForRoute } from '../../src/shell/sections';
import { routePattern } from '../../src/shell/surface-opens';
// The router reads a hosted page's address off the station tree
// (backlog 0bc2eb68); this spec reads it off the tree the floor serves.
const parseRoute = (path: string, search = '') => parseRouteAt(path, search, ADDRESSES);

const PAGE = '/engineering/registry/rules';
const TITLE = 'Rule authoring';
const NEW_RULE = '/engineering/registry/rules/new';
/// The editor's catalog path: a pattern, spelled the way surface-opens
/// records every open of it (routePattern), so the usage read and the
/// page march name the same surface.
const EDITOR = '/engineering/registry/rules/:ruleName';
const CASCADE = '/engineering/registry/dispatcher';

/// The page's one read, as ruleAuthoring.ts's listActiveRules spells it —
/// anchored, so the editor's `/api/dispatcher/rules/<name>/versions` is
/// not it.
const RULES = /\/api\/dispatcher\/rules$/;

const json = (r: Route, body: unknown, status = 200): Promise<void> =>
  r.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });

const ROWS = [
  {
    name: 'sensors-poll-every-5-minutes',
    schedule: { cadence: 'every-5-minutes', anchor_date: '2026-09-17' },
    when: null,
    do: [{ handler: 'sensor.poll', args: {} }],
    version: 1,
    status: 'active',
    why: 'A TIMER, the standing exemption — no event says five minutes passed.',
    authored: true,
    source: 'product',
  },
  {
    name: 'auto-park-on-gate-green',
    on_event: 'step.done.gate-verdict',
    when: 'metadata.verdict == "green"',
    do: [{ handler: 'jobs.auto-park', args: {} }],
    version: 2,
    status: 'active',
    why: 'A CROSS-PROTOCOL REACTOR — the gate and the dock are two protocols.',
    authored: true,
    source: 'product',
  },
  {
    name: 'tenant-reorder-on-low-stock',
    on_event: 'inventory.stock.low',
    when: null,
    do: [
      { handler: 'jobs.spawn', args: {} },
      { handler: 'notify.assignee', args: {} },
    ],
    version: 4,
    status: 'active',
    why: null,
    authored: false,
    source: 'tenant:algedonic',
  },
  {
    name: 'department-retros-weekly',
    schedule: { cadence: 'weekly', anchor_date: '2026-09-21' },
    when: null,
    do: [{ handler: 'retro.open', args: {} }],
    version: 7,
    status: 'active',
    why: 'A TIMER — a week passing is no packet.',
    authored: true,
    source: 'product',
  },
  {
    name: 'a-rule-with-no-trigger',
    when: null,
    do: [{ handler: 'jobs.spawn', args: {} }],
    version: 1,
    status: 'active',
    why: null,
    authored: false,
    source: 'product',
  },
];

/// The row names in the order the page must paint them: by name.
const SORTED = [...ROWS].map((r) => r.name).sort((a, b) => a.localeCompare(b));

const READ_REGISTRY = { dir: '/opt/boss/infra/dispatcher/rules', rules: 3, error: null };

const payload = (rules: unknown[], authored_registry: unknown = READ_REGISTRY) => ({
  rules,
  handler_emits: { 'jobs.auto-park': ['jobs.car.filed'], 'sensor.poll': [] },
  system_edges: [],
  authored_registry,
});

/// The activity read (gap 5, backlog 43c4451a): when each rule last fired
/// and its dead-letters, as boss-jobs http/rule_firings.rs answers it.
/// auto-park fired an hour before `now` and is idle; the tenant rule fired
/// two days ago and dead-lettered twice since — the stalled shape. The
/// five-minute poll fired on its last tick (the schedule runner records
/// its firings since 4b175523); the weekly retro and the triggerless row
/// have no firing row.
const FIRINGS = /\/api\/yard\/rule-firings$/;
const STALLED_JOB = 'a1b2c3d4-0000-4000-8000-000000000001';
const ACTIVITY = {
  now: '2026-09-24T12:00:00Z',
  retention_days: 30,
  firings: [
    { rule: 'auto-park-on-gate-green', fired_on: 'step.done.gate-verdict', fired_at: '2026-09-24T11:00:00Z' },
    { rule: 'tenant-reorder-on-low-stock', fired_on: 'inventory.stock.low', fired_at: '2026-09-22T12:00:00Z' },
    { rule: 'sensors-poll-every-5-minutes', fired_on: 'clock.tick', fired_at: '2026-09-24T11:55:00Z' },
  ],
  firings_error: null,
  dead_letters: [
    { rule: 'tenant-reorder-on-low-stock', packets: 2, unrouted: 0, newest_at: '2026-09-24T11:45:00Z', newest_job_id: STALLED_JOB },
  ],
  dead_letters_error: null,
};

async function install(page: Page, rules: unknown[] = ROWS): Promise<void> {
  await installSmokeMocks(page);
  await page.route(RULES, (r) => json(r, payload(rules)));
  await page.route(FIRINGS, (r) => json(r, ACTIVITY));
}

/// The shell's own write: App.svelte posts one surface-open per
/// navigation (shell/surface-opens.ts), on every route alike. It is
/// chrome, not a control of this page, so the page's write count
/// excludes it — and only it.

/// Every non-GET issued from the moment it is installed.
function watchWrites(page: Page): Request[] {
  const writes: Request[] = [];
  page.on('request', (r) => {
    const url = r.url();
    if (url.includes('/api/') && r.method() !== 'GET' && isPageWrite(r.method(), new URL(url).pathname)) {
      writes.push(r);
    }
  });
  return writes;
}

const catalogPaths = (): Set<string> =>
  new Set(Object.values(ROUTE_CATALOG).map((r) => pagePath(r as NavItem, ADDRESSES) ?? `unplaced:${r.id}`));

/// The section a path lights, when that section is a ROUTE_CATALOG key.
/// Read from nav-catalog.ts and sections.ts, never from a second list.
function catalogued(path: string): string | null {
  const section = sectionForRoute(parseRoute(path));
  return section in ROUTE_CATALOG ? section : null;
}

const SUBTITLE = (n: string) => `${n} — the side-effect wiring boss-dispatcher runs`;
/// The header under a failed read (backlog 14371116), in the words the
/// step-plugins page uses for the same state.
const COUNT_UNKNOWN = 'Rule count unknown — the registry read failed';
const GUIDANCE =
  "A rule lasts when it is written down: a file under infra/dispatcher/rules/, or a tenant's seeds/rules.toml.";
const EMPTY = 'No active dispatcher rules. A rule is authored as a file or a tenant seed — + New rule says how.';

async function backHere(page: Page, rows: number): Promise<void> {
  await page.goBack();
  await expect(page).toHaveURL((u) => u.pathname === PAGE);
  await expect(page.locator('h1').first()).toHaveText(TITLE);
  await expect(page.locator('.catalog tbody tr')).toHaveCount(rows);
}

test.describe('/engineering/registry/rules — the rows', () => {
  test('authoring has its own heading and catalog name, distinct from the cascade', async ({ page }) => {
    await install(page);
    await mountPage(page, PAGE);
    await expect(page.getByRole('heading', { level: 1, name: 'Rule authoring', exact: true })).toBeVisible();
    expect(ROUTE_CATALOG['system-dispatcher-rules'].label).toBe('Rule authoring');
    expect(ROUTE_CATALOG['system-dispatcher'].label).toBe('Dispatcher rules');
    await page.locator('.catalog a.breadcrumb').click();
    await expect(page).toHaveURL((u) => u.pathname === CASCADE);
    await expect(page.getByRole('heading', { level: 1 })).toHaveText('Dispatcher rules — reactive cascade');
  });

  test('header, guidance line, and one row per rule sorted by name with seven columns', async ({ page }) => {
    await install(page);
    // The sidebar draws rows for a signed-in role (AppShell `visible`).
    await signInWithPolicy(page);
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });

    const header = page.locator('.catalog header.exec-header');
    await expect(header.locator('.exec-eyebrow')).toHaveText('Platform · Dispatcher rules');
    await expect(header.locator('h1')).toHaveText(TITLE);
    await expect(header.locator('p')).toHaveText(SUBTITLE('5 active rules'));
    await expect(page.locator('.catalog').getByText(GUIDANCE)).toHaveCount(1);

    const section = page.locator('.catalog section.tab-section');
    await expect(section).toHaveCount(1);
    expect((await section.locator('h3').textContent())?.trim()).toBe('Active rules');
    const heads = await section.locator('thead th').allTextContents();
    expect(heads.map((h) => h.trim())).toEqual([
      'Rule', 'Trigger', 'Handler', 'Version', 'Declared by', 'Last fired', 'Dead-letters',
    ]);

    await expect(page.locator('.catalog tbody tr td:first-child a')).toHaveText(SORTED);
    const row = (name: string) => page.locator('.catalog tbody tr').filter({ hasText: name });
    // Every cell after the name, which also folds the why (below).
    const rest = (name: string) => row(name).locator('td:nth-child(n+2)');
    // describeTrigger's three branches: an event, a schedule (both cadence
    // spellings), and neither; the when guard under its trigger; the
    // handler where a do count stood; who declared the rule (gap 4). The
    // last two cells are gap 5's: an idle event rule, the stalled one,
    // scheduled rules (one fired on its tick, one silent in the window —
    // 4b175523) and a rule with no firing row.
    await expect(rest('auto-park-on-gate-green')).toHaveText([
      'on step.done.gate-verdict when metadata.verdict == "green"', 'jobs.auto-park', '2', 'file',
      '1h ago', 'none',
    ]);
    await expect(rest('sensors-poll-every-5-minutes')).toHaveText([
      'every 5 minutes · from 2026-09-17', 'sensor.poll', '1', 'file', '5m ago', 'none',
    ]);
    await expect(rest('department-retros-weekly')).toHaveText([
      'every week · from 2026-09-21', 'retro.open', '7', 'file', 'none in 30d', 'none',
    ]);
    await expect(rest('tenant-reorder-on-low-stock')).toHaveText([
      'on inventory.stock.low', 'jobs.spawn, notify.assignee', '4', 'tenant:algedonic', '2d ago',
      '2, newest 15m ago — failing since its last firing',
    ]);
    await expect(rest('a-rule-with-no-trigger')).toHaveText([
      'no trigger recorded', 'jobs.spawn', '1', 'live only', 'none in 30d', 'none',
    ]);

    // GAP 4 (backlog f9e34a2c), fixed: the live-only product rule is the
    // one row marked as drift, and its hover says what that costs; a
    // tenant rule is authored:false too and is NOT drift.
    await expect(page.locator('.catalog td.provenance.drift')).toHaveCount(1);
    await expect(row('a-rule-with-no-trigger').locator('td.provenance')).toHaveClass(/drift/);
    await expect(row('a-rule-with-no-trigger').locator('td.provenance')).toHaveAttribute(
      'title', /next boot retires it/,
    );
    await expect(row('tenant-reorder-on-low-stock').locator('td.provenance')).not.toHaveClass(/drift/);
    // Each why is folded under its rule's name, and opens to its text.
    await expect(page.locator('.catalog details.why')).toHaveCount(3);
    await expect(row('tenant-reorder-on-low-stock').locator('details.why')).toHaveCount(0);
    const why = row('auto-park-on-gate-green').locator('details.why');
    await expect(why.getByText('the gate and the dock are two protocols')).toBeHidden();
    await why.locator('summary').click();
    await expect(why.getByText('the gate and the dock are two protocols')).toBeVisible();
    // A healthy authored registry says nothing above the table.
    await expect(page.locator('.catalog .registry-unread')).toHaveCount(0);

    // GAP 6 (backlog 0a98d93f), fixed: the page is reached the way its
    // siblings are — a row of its own in the Engineering sidebar since
    // backlog 92bfcb04 (a Rules tab before) — and it lights the
    // cascade's row, as the editor does. It was rendered bare, and 0 of
    // 784 surface-opens reached it.
    await expect(page.locator('.shell-sidebar a.shell-nav-item', { hasText: 'Rule authoring' })).toHaveAttribute('href', PAGE);
    await expect(page.locator('.shell-sidebar a.shell-nav-item-active')).toHaveText('Dispatcher rules');
  });

  test('one rule says rule in the singular', async ({ page }) => {
    await install(page, [ROWS[1]!]);
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });
    await expect(page.locator('.catalog header.exec-header p')).toHaveText(SUBTITLE('1 active rule'));
  });

  test('while the read is in flight the header says Loading… and nothing else claims a state', async ({ page }) => {
    await installSmokeMocks(page);
    let release: () => void = () => {};
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    await page.route(RULES, async (r) => {
      await held;
      await json(r, payload(ROWS));
    });
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });

    await expect(page.locator('.catalog header.exec-header p')).toHaveText('Loading…');
    await expect(page.getByText('No active dispatcher rules')).toHaveCount(0);
    await expect(page.getByText('Failed to load')).toHaveCount(0);
    await expect(page.locator('.catalog table')).toHaveCount(0);

    release();
    await expect(page.locator('.catalog header.exec-header p')).toHaveText(SUBTITLE('5 active rules'));
    await expect(page.locator('.catalog tbody tr')).toHaveCount(ROWS.length);
  });
});

test.describe('/engineering/registry/rules — a stalled rule and an idle one are two rows (gap 5)', () => {
  test('the stalled rule says failing and links the packet holding its newest dead-letter', async ({ page }) => {
    const reads: string[] = [];
    page.on('request', (r) => {
      if (FIRINGS.test(new URL(r.url()).pathname)) reads.push(r.url());
    });
    await install(page);
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });
    await expect(page.locator('.catalog tbody tr')).toHaveCount(ROWS.length);
    expect(await settledReads(page, () => reads.length, 1)).toBe(1);

    const cell = (name: string) =>
      page.locator('.catalog tbody tr').filter({ hasText: name }).locator('td.dead-letters');
    await expect(cell('tenant-reorder-on-low-stock')).toHaveClass(/failing/);
    await expect(cell('auto-park-on-gate-green')).not.toHaveClass(/failing/);
    await expect(page.locator('.catalog td.dead-letters.failing')).toHaveCount(1);

    const link = cell('tenant-reorder-on-low-stock').locator('a');
    await expect(link).toHaveAttribute('href', `/jobs/${STALLED_JOB}`);
    expect(parseRoute(`/jobs/${STALLED_JOB}`)).toEqual({ kind: 'jobDetail', jobId: STALLED_JOB });
    // The hover names the instants, so "1h ago" can be checked.
    await expect(
      page.locator('.catalog tbody tr').filter({ hasText: 'auto-park-on-gate-green' }).locator('td').nth(5),
    ).toHaveAttribute('title', 'fired 2026-09-24T11:00:00Z on step.done.gate-verdict');
  });

  // Backlog bd506215: a narrowed scope is served the rules and refused
  // the firing record (d0058c92) — both halves null with the refusal's
  // own words. That is the policy working: never "unknown", never failing.
  test('an activity record withheld by policy scope says not in your policy scope in every cell', async ({ page }) => {
    const why =
      "this caller's policy scope does not read every packet, and the firing record is not scoped by packet, so neither it nor the dead-letters beside it are read for it — withheld";
    await installSmokeMocks(page);
    await page.route(RULES, (r) => json(r, payload(ROWS)));
    await page.route(FIRINGS, (r) =>
      json(r, { ...ACTIVITY, firings: null, firings_error: why, dead_letters: null, dead_letters_error: why, withheld: true }),
    );
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });

    await expect(page.locator('.catalog tbody tr')).toHaveCount(ROWS.length);
    const scope = Array(ROWS.length).fill('not in your policy scope');
    await expect(page.locator('.catalog tbody td:nth-child(6)')).toHaveText(scope);
    await expect(page.locator('.catalog tbody td:nth-child(7)')).toHaveText(scope);
    await expect(page.locator('.catalog tbody td:nth-child(6)').first()).toHaveAttribute('title', why);
    await expect(page.locator('.catalog td.dead-letters.failing')).toHaveCount(0);
  });

  test('an activity read that fails leaves the rules painted and every activity cell unknown', async ({ page }) => {
    await installSmokeMocks(page);
    await page.route(RULES, (r) => json(r, payload(ROWS)));
    await page.route(FIRINGS, (r) => r.fulfill({ status: 503, contentType: 'text/plain', body: 'jobs down' }));
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });

    await expect(page.locator('.catalog tbody tr')).toHaveCount(ROWS.length);
    await expect(page.locator('.catalog header.exec-header p')).toHaveText(SUBTITLE('5 active rules'));
    // Unknown, never "none" — a failed read painted as no failures is a
    // stopped rule reading healthy.
    await expect(page.locator('.catalog tbody td:nth-child(6)')).toHaveText(Array(ROWS.length).fill('unknown'));
    await expect(page.locator('.catalog tbody td:nth-child(7)')).toHaveText(Array(ROWS.length).fill('unknown'));
    await expect(page.locator('.catalog tbody td:nth-child(7)').first()).toHaveAttribute('title', /HTTP 503/);
  });
});

test.describe('/engineering/registry/rules — the controls', () => {
  test('one unfiltered read, no buttons, no forms, no writes, and one link per rule plus three', async ({ page }) => {
    const writes = watchWrites(page);
    const reads: string[] = [];
    page.on('request', (r) => {
      if (RULES.test(new URL(r.url()).pathname)) reads.push(r.url());
    });
    await install(page);
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });
    await expect(page.locator('.catalog tbody tr')).toHaveCount(ROWS.length);

    expect(await settledReads(page, () => reads.length, 1)).toBe(1);
    expect(new URL(reads[0]!).search, 'the page reads every active rule, unfiltered').toBe('');
    await expect(page.locator('.catalog button')).toHaveCount(0);
    await expect(page.locator('.catalog form')).toHaveCount(0);
    // The breadcrumb, the header's "+ New rule", the rows, and the one
    // dead-letter count that names a packet (gap 5). The empty state's
    // inline "+ New rule" is absent while rules exist.
    await expect(page.locator('.catalog a')).toHaveCount(3 + ROWS.length);
    await expect(page.getByRole('link', { name: '+ New rule' })).toHaveCount(1);
    expect(writes.map((w) => `${w.method()} ${w.url()}`)).toEqual([]);
  });

  test('the registry rows, Rule authoring among them, land on catalogued routes, and back returns here', async ({ page }) => {
    // GAP 6 (backlog 0a98d93f): the Engineering sidebar is the way in (a
    // tab strip until backlog 92bfcb04). Before it the only in-app
    // entries were the cascade's "Edit rules →" link and this page's own
    // breadcrumb.
    const writes = watchWrites(page);
    await install(page);
    // The sidebar draws rows for a signed-in role (AppShell `visible`).
    await signInWithPolicy(page);
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });

    const tabs = page.locator('.shell-sidebar a.shell-nav-item[href^="/engineering/registry"]');
    await expect(tabs).toHaveText(['Registry', 'Step plugins', 'Dispatcher rules', 'Subjects & Classes', 'Protocol drift', 'Agents', 'Rule authoring']);
    await expect(tabs.nth(6)).toHaveAttribute('href', PAGE);
    await expect(page.locator('.shell-sidebar a.shell-nav-item-active')).toHaveText('Dispatcher rules');
    await expect(page.locator('.shell-sidebar .shell-nav button')).toHaveCount(0);
    const hrefs = await tabs.evaluateAll((as) => as.map((a) => a.getAttribute('href') ?? ''));
    for (const h of hrefs) {
      expect(catalogPaths().has(h), `${h} is a ROUTE_CATALOG path`).toBe(true);
      expect(catalogued(h), `${h} lights a catalogued section`).not.toBeNull();
    }

    for (const [i, h] of hrefs.entries()) {
      if (h === PAGE) continue;
      await tabs.nth(i).click();
      await expect(page).toHaveURL((u) => u.pathname === h);
      await backHere(page, ROWS.length);
    }
    expect(writes.map((w) => `${w.method()} ${w.url()}`)).toEqual([]);
  });

  test('the breadcrumb lands on the catalogued cascade, and back returns here', async ({ page }) => {
    await install(page);
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });

    const crumb = page.locator('.catalog a.breadcrumb');
    await expect(crumb).toHaveText('← Dispatcher cascade');
    await expect(crumb).toHaveAttribute('href', CASCADE);
    expect(catalogPaths().has(CASCADE), `${CASCADE} is a ROUTE_CATALOG path`).toBe(true);
    expect(catalogued(CASCADE)).toBe('system-dispatcher');

    await crumb.click();
    await expect(page).toHaveURL((u) => u.pathname === CASCADE);
    await expect(page.locator('h1').first()).toHaveText('Dispatcher rules — reactive cascade');
    await backHere(page, ROWS.length);
  });

  test('"+ New rule" lands on the authoring guidance, writes nothing, and back returns here', async ({ page }) => {
    const writes = watchWrites(page);
    await install(page);
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });

    const create = page.getByRole('link', { name: '+ New rule' });
    await expect(create).toHaveAttribute('href', NEW_RULE);
    // It is a link dressed as the page's primary button.
    await expect(create).toHaveClass(/(^|\s)btn-primary(\s|$)/);
    expect(parseRoute(NEW_RULE)).toEqual({ kind: 'dispatcherRuleEdit', ruleName: 'new' });
    // GAP 7 (backlog 3071e235), closed: the router places the guidance,
    // it lights the cascade's section, and the surface it opens is the
    // editor's own ROUTE_CATALOG path — it used to share this list's.
    expect(routePattern(parseRoute(NEW_RULE), NEW_RULE)).toBe(EDITOR);
    expect(catalogPaths().has(EDITOR), `${EDITOR} is a ROUTE_CATALOG path (gap 7)`).toBe(true);
    expect(catalogued(NEW_RULE)).toBe('system-dispatcher');

    await create.click();
    await expect(page).toHaveURL((u) => u.pathname === NEW_RULE);
    await expect(page.locator('h1').first()).toHaveText('New dispatcher rule');
    await backHere(page, ROWS.length);
    expect(writes.map((w) => `${w.method()} ${w.url()}`)).toEqual([]);
  });

  test('each rule name links to its editor, and back returns here', async ({ page }) => {
    await install(page);
    const target = ROWS[1]!;
    await page.route(/\/api\/dispatcher\/rules\/auto-park-on-gate-green\/versions$/, (r) =>
      json(r, [{
        name: target.name, version: 2, status: 'active', on_event: target.on_event, when: null,
        do: target.do, delay: null, created_at: '2026-09-20T00:00:00Z',
      }]),
    );
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });

    const rowLinks = page.locator('.catalog tbody td:first-child a');
    await expect(rowLinks).toHaveCount(ROWS.length);
    const hrefs = await rowLinks.evaluateAll((as) => as.map((a) => a.getAttribute('href') ?? ''));
    expect(hrefs).toEqual(SORTED.map((n) => `${PAGE}/${encodeURIComponent(n)}`));
    for (const [i, h] of hrefs.entries()) {
      expect(parseRoute(h), h).toEqual({ kind: 'dispatcherRuleEdit', ruleName: SORTED[i] });
      // GAP 7 (backlog 3071e235), closed as above: placed, lights the
      // cascade's section, and opens the editor's own catalog path.
      expect(routePattern(parseRoute(h), h), h).toBe(EDITOR);
      expect(catalogPaths().has(EDITOR), `${EDITOR} is a ROUTE_CATALOG path (gap 7)`).toBe(true);
      expect(catalogued(h)).toBe('system-dispatcher');
    }

    await page.getByRole('link', { name: 'auto-park-on-gate-green', exact: true }).click();
    await expect(page).toHaveURL((u) => u.pathname === `${PAGE}/auto-park-on-gate-green`);
    await expect(page.locator('h1').first()).toHaveText('auto-park-on-gate-green');
    await expect(page.locator('header.exec-header p')).toHaveText('1 version · active v2');
    await backHere(page, ROWS.length);
  });
});

test.describe('/engineering/registry/rules — empty and failed are never the same paint', () => {
  test('an empty registry says so, links to the guidance, and shows no failure line', async ({ page }) => {
    await install(page, []);
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });

    const empty = page.locator('.catalog p.empty');
    await expect(empty).toHaveText(EMPTY);
    await expect(page.locator('.catalog header.exec-header p')).toHaveText(SUBTITLE('0 active rules'));
    await expect(page.locator('.catalog table')).toHaveCount(0);
    await expect(page.locator(FAILURE_MARKER)).toHaveCount(0);
    await expect(page.getByText('Failed to load')).toHaveCount(0);

    // The breadcrumb, the header's "+ New rule", and the inline one.
    await expect(page.locator('.catalog a')).toHaveCount(3);
    const inline = empty.getByRole('link', { name: '+ New rule' });
    await expect(inline).toHaveAttribute('href', NEW_RULE);
    await inline.click();
    await expect(page).toHaveURL((u) => u.pathname === NEW_RULE);
    await expect(page.locator('h1').first()).toHaveText('New dispatcher rule');
    await page.goBack();
    await expect(page).toHaveURL((u) => u.pathname === PAGE);
    await expect(page.locator('.catalog p.empty')).toHaveText(EMPTY);
  });

  test('a refused read says "Failed to load" with the status, never the empty-state copy', async ({ page }) => {
    await installSmokeMocks(page);
    await page.route(RULES, (r) => r.fulfill({ status: 503, contentType: 'text/plain', body: 'dispatcher down' }));
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });

    const failure = page.locator('.catalog p.empty');
    await expect(failure).toHaveText('Failed to load: HTTP 503: dispatcher down');
    await expect(page.getByText('No active dispatcher rules')).toHaveCount(0);
    await expect(page.locator('.catalog table')).toHaveCount(0);
    // The one action stays reachable under a failed read.
    await expect(page.getByRole('link', { name: '+ New rule' })).toHaveCount(1);

    // GAP 2 (backlog cae1a377), closed: the line carries the shared
    // FAILURE_MARKER and role=alert, so outage-crawl asserts this route
    // instead of holding it in SILENT.
    await expect(page.locator(FAILURE_MARKER)).toHaveCount(1);
    await expect(page.locator('.catalog [role=alert]')).toHaveCount(1);
    await expect(page.locator(`.catalog ${FAILURE_MARKER}[role=alert]`)).toHaveText(
      'Failed to load: HTTP 503: dispatcher down',
    );

    // GAP 1 (backlog 14371116), closed: a failed read leaves the count
    // unknown, and the header says so rather than counting nothing as
    // "0 active rules" — the empty registry's words, asserted above.
    const subtitle = page.locator('.catalog header.exec-header p');
    await expect(subtitle).toHaveText(COUNT_UNKNOWN);
    await expect(subtitle).not.toContainText(/\d/);
  });

  test('a 200 whose body carries an error is a failure, not an empty registry', async ({ page }) => {
    // What the dispatcher answers when dispatcher_rules will not load:
    // HTTP 200, no rules, and `error` spelled `load dispatcher_rules: <e>`
    // (boss-dispatcher http.rs `rules`). listActiveRules throws it.
    await installSmokeMocks(page);
    await page.route(RULES, (r) =>
      json(r, {
        rules: [],
        handler_emits: {},
        system_edges: [],
        authored_registry: null,
        error: 'load dispatcher_rules: relation "dispatcher_rules" does not exist',
      }),
    );
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });

    await expect(page.locator('.catalog p.empty')).toHaveText(
      'Failed to load: load dispatcher_rules: relation "dispatcher_rules" does not exist',
    );
    await expect(page.getByText('No active dispatcher rules')).toHaveCount(0);
    await expect(page.locator('.catalog table')).toHaveCount(0);
    // GAPS 1 and 2 again, closed on this branch too: a marked line, and
    // a header that does not count what it could not read.
    await expect(page.locator(`.catalog ${FAILURE_MARKER}[role=alert]`)).toHaveCount(1);
    await expect(page.locator('.catalog header.exec-header p')).toHaveText(COUNT_UNKNOWN);
  });

  test('rules that read under an unreadable authored registry say so, and no row reads as drift', async ({ page }) => {
    // GAP 4 (backlog f9e34a2c): with BOSS_DISPATCHER_RULES unset every
    // product row serves authored:false, why:null — the case http.rs
    // the_response_says_why_the_whys_are_missing was built to tell apart.
    // The page says it above the table rather than marking 4 rows as
    // live-only.
    const unset = { dir: null, rules: 0, error: 'BOSS_DISPATCHER_RULES is not set' };
    const unread = ROWS.map((r) => (r.source === 'product' ? { ...r, why: null, authored: false } : r));
    await installSmokeMocks(page);
    await page.route(RULES, (r) => json(r, payload(unread, unset)));
    await page.route(FIRINGS, (r) => json(r, ACTIVITY));
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });

    await expect(page.locator('.catalog tbody tr')).toHaveCount(ROWS.length);
    await expect(page.locator('.catalog .registry-unread[role=status]')).toHaveText(
      "The authored registry could not be read (no directory set): BOSS_DISPATCHER_RULES is not set — no rule's why or file can be shown.",
    );
    // Not a failed read: the rules painted, and the failure marker is absent.
    await expect(page.locator(FAILURE_MARKER)).toHaveCount(0);
    await expect(page.locator('.catalog td.provenance.drift')).toHaveCount(0);
    await expect(page.locator('.catalog tbody td.provenance')).toHaveText(
      SORTED.map((n) => (n === 'tenant-reorder-on-low-stock' ? 'tenant:algedonic' : 'unknown')),
    );
    await expect(page.locator('.catalog details.why')).toHaveCount(0);
  });
});
